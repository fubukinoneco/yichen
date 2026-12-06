import type {
  ResourceUseModuleOpenTicket,
  ResourceUseModuleReferenceReleaseRequest,
} from "../../../../../.tmp/yichen-contracts/index.js";

type TicketOwner = {
  ticket: ResourceUseModuleOpenTicket;
  sessionId: string | null;
};

export class ResourceUseModuleReferenceLedger {
  private readonly owners = new Map<string, TicketOwner>();

  constructor(
    private readonly releaseTicket: (request: ResourceUseModuleReferenceReleaseRequest) => Promise<unknown>,
  ) {}

  accept(ticket: ResourceUseModuleOpenTicket): void {
    if (ticket.source.kind !== "original_file") throw new Error("resource.use_reference_kind_invalid");
    const references = [ticket.source.read_reference_id, ticket.source.write_reference_id]
      .filter((reference): reference is string => reference !== null);
    const owner: TicketOwner = { ticket, sessionId: null, };
    for (const reference of references) {
      if (this.owners.has(reference)) throw new Error("resource.use_reference_owner_conflict");
    }
    for (const reference of references) this.owners.set(reference, owner);
  }

  opened(ticket: ResourceUseModuleOpenTicket, sessionId: string): void {
    if (ticket.source.kind !== "original_file") return;
    const owner = this.owners.get(ticket.source.read_reference_id);
    if (owner?.ticket.ticket_id === ticket.ticket_id) owner.sessionId = sessionId;
  }

  forget(ticket: ResourceUseModuleOpenTicket): void {
    if (ticket.source.kind !== "original_file") return;
    for (const reference of [ticket.source.read_reference_id, ticket.source.write_reference_id]) {
      if (reference !== null && this.owners.get(reference)?.ticket.ticket_id === ticket.ticket_id) {
        this.owners.delete(reference);
      }
    }
  }

  async release(references: readonly string[]): Promise<boolean> {
    const owners = new Set<TicketOwner>();
    for (const reference of references) {
      const owner = this.owners.get(reference);
      if (owner === undefined) return false;
      owners.add(owner);
    }
    for (const owner of owners) {
      await this.releaseTicket({
        use_id: owner.ticket.use_id,
        ticket_id: owner.ticket.ticket_id,
        session_id: owner.sessionId,
      });
      this.forget(owner.ticket);
    }
    return true;
  }
}
