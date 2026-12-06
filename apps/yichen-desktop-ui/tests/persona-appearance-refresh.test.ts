import assert from "node:assert/strict";
import test from "node:test";
import { withPersonaAppearanceRefresh } from "../src/components/settings/beichen/persona-appearance-refresh.js";
import {
  type BeichenGovernanceBridgeRequest,
  type BeichenGovernanceBridgeResponse,
  dispatchBeichenGovernanceBridgeRequest,
} from "../src/platform/beichen-governance-runtime.js";

function request(
  action: "credential_override_adopt" | "proposal_get",
  proposalId = "proposal-1",
): BeichenGovernanceBridgeRequest {
  const base = {
    source: "yichen.beichen.governance" as const,
    version: 1 as const,
    request_id: `request-${action}-${proposalId}`,
  };
  return action === "proposal_get"
    ? { ...base, action, payload: { proposal_id: proposalId } }
    : {
        ...base,
        action,
        payload: {
          proposal_id: proposalId,
          voter_person_id: "PID_PERSON_01",
          password: "test-password",
        },
      };
}

function proposal(
  proposalId = "proposal-1",
  kind = "persona_update",
  state = "applied",
) {
  return { proposal_id: proposalId, kind, state };
}

function response(
  incoming: BeichenGovernanceBridgeRequest,
  result: unknown,
): BeichenGovernanceBridgeResponse {
  return {
    source: "yichen.desktop.governance",
    version: 1,
    request_id: incoming.request_id,
    ok: true,
    result,
  };
}

test("applied persona adoption refreshes once without waiting for appearance IO", async () => {
  let refreshes = 0;
  let finishRefresh: (() => void) | undefined;
  const waiting = new Promise<void>((resolve) => {
    finishRefresh = resolve;
  });
  const dispatch = withPersonaAppearanceRefresh(
    (incoming) =>
      dispatchBeichenGovernanceBridgeRequest(
        incoming,
        async <T>() =>
          (incoming.action === "proposal_get"
            ? { proposal: proposal() }
            : proposal()) as T,
      ),
    () => {
      refreshes += 1;
      return waiting;
    },
    () => true,
  );
  const result = await dispatch(request("credential_override_adopt"));
  assert.equal(result.ok, true);
  assert.equal(refreshes, 1);
  await dispatch(request("proposal_get"));
  await dispatch(request("credential_override_adopt"));
  assert.equal(refreshes, 1);
  finishRefresh?.();
});

test("proposal_get can recover an applied result but ignores other states and kinds", async () => {
  let refreshes = 0;
  let record: unknown = proposal("proposal-1", "persona_update", "pending");
  const dispatch = withPersonaAppearanceRefresh(
    async (incoming) => response(incoming, { proposal: record }),
    () => {
      refreshes += 1;
    },
    () => true,
  );
  await dispatch(request("proposal_get"));
  record = proposal("proposal-1", "work_mode_update");
  await dispatch(request("proposal_get"));
  record = { proposal_id: "proposal-1", state: "applied" };
  await dispatch(request("proposal_get"));
  record = proposal("wrong-proposal");
  await dispatch(request("proposal_get"));
  assert.equal(refreshes, 0);
  record = proposal();
  await dispatch(request("proposal_get"));
  await dispatch(request("proposal_get"));
  assert.equal(refreshes, 1);
  record = proposal("proposal-2");
  await dispatch(request("proposal_get", "proposal-2"));
  assert.equal(refreshes, 2);
});

test("refresh failures preserve successful governance receipts and stay deduplicated", async () => {
  for (const synchronous of [false, true]) {
    const incoming = request("credential_override_adopt");
    const receipt = response(incoming, proposal());
    let refreshes = 0;
    const dispatch = withPersonaAppearanceRefresh(
      async () => receipt,
      () => {
        refreshes += 1;
        if (synchronous) throw new Error("appearance unavailable");
        return Promise.reject(new Error("appearance unavailable"));
      },
      () => true,
    );
    assert.equal(await dispatch(incoming), receipt);
    assert.equal(await dispatch(incoming), receipt);
    assert.equal(refreshes, 1);
  }
});

test("failed responses and responses from a retired panel never refresh appearance", async () => {
  let refreshes = 0;
  let active = true;
  const incoming = request("credential_override_adopt");
  const dispatch = withPersonaAppearanceRefresh(
    async () => {
      active = false;
      return response(incoming, proposal());
    },
    () => {
      refreshes += 1;
    },
    () => active,
  );
  await dispatch(incoming);
  const failed: BeichenGovernanceBridgeResponse = {
    source: "yichen.desktop.governance",
    version: 1,
    request_id: incoming.request_id,
    ok: false,
    error_code: "governance_credential.forbidden",
  };
  const failDispatch = withPersonaAppearanceRefresh(
    async () => failed,
    () => {
      refreshes += 1;
    },
    () => true,
  );
  assert.equal(await failDispatch(incoming), failed);
  assert.equal(refreshes, 0);
});
