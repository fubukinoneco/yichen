import assert from "node:assert/strict";
import test from "node:test";
import type {
  ResourceUseModuleOpenTicket,
  ResourceUseModuleReferenceReleaseRequest,
} from "../../../.tmp/yichen-contracts/index.js";
import { ResourceUseModuleReferenceLedger } from "../src/components/resources/resource-use-module-references.js";

function ticket(id: string): ResourceUseModuleOpenTicket {
  return {
    use_id: `use-${id}`,
    ticket_id: `ticket-${id}`,
    module_id: "system.notebook",
    source_id: "same-original-source",
    instance_policy: "reuse_or_create",
    requested_instance_id: null,
    source: {
      kind: "original_file",
      read_reference_id: `read-${id}`,
      write_reference_id: `write-${id}`,
      display_name: "source.txt",
      mime_type: "text/plain",
      size_bytes: 8,
      original_extension: "txt",
    },
  };
}

test("module reference release is ticket-scoped and reuse cannot release the existing source", async () => {
  const requests: ResourceUseModuleReferenceReleaseRequest[] = [];
  const ledger = new ResourceUseModuleReferenceLedger(async (request) => { requests.push(request); });
  const existing = ticket("existing");
  const unused = ticket("unused");
  ledger.accept(existing);
  ledger.opened(existing, "source-session-existing");
  ledger.accept(unused);
  assert.equal(await ledger.release(["unknown-reference"]), false);
  assert.equal(await ledger.release(["read-unused", "unknown-reference"]), false);
  assert.deepEqual(requests, []);
  assert.equal(await ledger.release(["read-unused", "write-unused"]), true);
  assert.deepEqual(requests, [{ use_id: "use-unused", ticket_id: "ticket-unused", session_id: null }]);
  assert.equal(await ledger.release(["read-unused"]), false);
  assert.equal(await ledger.release(["read-existing", "write-existing"]), true);
  assert.deepEqual(requests[1], { use_id: "use-existing", ticket_id: "ticket-existing", session_id: "source-session-existing" });
});

test("failed reference release retains its ownership for one exact retry", async () => {
  let calls = 0;
  const ledger = new ResourceUseModuleReferenceLedger(async (request) => {
    calls += 1;
    assert.deepEqual(request, { use_id: "use-retry", ticket_id: "ticket-retry", session_id: "real-session" });
    if (calls === 1) throw new Error("transport interrupted");
  });
  const owned = ticket("retry");
  ledger.accept(owned);
  ledger.opened(owned, "real-session");
  await assert.rejects(ledger.release(["read-retry", "write-retry"]), /transport interrupted/);
  assert.equal(await ledger.release(["read-retry", "write-retry"]), true);
  assert.equal(calls, 2);
  assert.equal(await ledger.release(["read-retry"]), false);
});
