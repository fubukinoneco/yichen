import { DesktopRuntimeError, invokeDesktopCommand } from "../../platform/ipc-client.js";
import type { InteractivePendingTurn } from "./interactive-session-state.js";

export type ComposerScope = Readonly<{
  person: string; workspace: string; project: string; conversation: string; owner_epoch: number; design?: true;
}>;
type PrivateRecord = Readonly<{ text: string; revision: number; pending: InteractivePendingTurn | null }>;
type Snapshot = { login: string; revision: string | null; record: string | null };
export type PrivateComposerPort = {
  read(): Promise<Snapshot>;
  replace(login: string, expected: string | null, record: string | null): Promise<{ revision: string | null }>;
};
export function privateComposerPort(scope: ComposerScope): PrivateComposerPort {
  const call = <R,>(action: object) => invokeDesktopCommand<object, R>("desktop_private_composer", "desktop.private_composer", { ...scope, action });
  return { read: () => call<Snapshot>({ kind: "read" }),
    replace: (login, expected, record) => call<{ revision: string | null }>({ kind: "replace", login, expected, record }) };
}

const writes = new Set<Promise<void>>();
export async function settlePrivateComposerWrites() {
  while (writes.size > 0) await Promise.all([...writes]);
}

// The native cap applies to the entire serialized replacement, including pending receipts.
const maxRecordBytes = 256 * 1024;
const encoder = new TextEncoder();
const revisionToken = /^[a-f0-9]{32}$/u;
export class PrivateComposerRecordTooLarge extends Error {}
export class PrivateComposerConflict extends Error {}
export class PrivateComposerAccessLost extends Error {}

function parseSnapshot(snap: Snapshot, expectedLogin?: string): PrivateRecord | null {
  if (typeof snap?.login !== "string" || !/^[a-f0-9]{64}$/u.test(snap.login))
    throw new Error("draft_snapshot_invalid");
  if (expectedLogin !== undefined && snap.login !== expectedLogin) throw new PrivateComposerAccessLost("draft_login_changed");
  if ((snap.revision !== null && (typeof snap.revision !== "string" || !revisionToken.test(snap.revision))) ||
      (snap.record !== null && (snap.revision === null || typeof snap.record !== "string")))
    throw new Error("draft_snapshot_invalid");
  if (snap.record === null) return null;
  const record: PrivateRecord = JSON.parse(snap.record);
  if (record === null || typeof record.text !== "string" || !Number.isSafeInteger(record.revision) ||
      (record.pending !== null && (record.pending?.state !== "unknown" ||
        !["start", "queue", "steer"].includes(record.pending.command?.action))))
    throw new Error("draft_invalid");
  return record;
}

// One writer per retained session state. Never replay a stored operation: a
// restored request is used only by the existing read-only receipt reconciler.
export class PrivateComposer {
  #login: string | null = null;
  #revision: string | null = null;
  #saved: string | null = null;
  #wanted: string | null = null;
  #flight: Promise<void> | null = null;
  #blocked = false;
  #uncertain: { first: string | null; last: string | null } | null = null;
  #generation = 0;
  constructor(private port: PrivateComposerPort) {}
  get authorized() { return this.#login !== null; }

  async open(): Promise<PrivateRecord | null> {
    const generation = ++this.#generation;
    const snap = await this.port.read();
    if (generation !== this.#generation) throw new Error("draft_revoked");
    const record = parseSnapshot(snap);
    this.#login = snap.login;
    this.#revision = snap.revision;
    this.#saved = this.#wanted = snap.record;
    this.#blocked = false;
    this.#uncertain = null;
    return record;
  }

  async recheck(loadSaved = false): Promise<PrivateRecord | null> {
    const login = this.#login;
    if (login === null || this.#flight !== null) throw new Error("draft_snapshot_unavailable");
    const generation = this.#generation;
    const snap = await this.port.read();
    if (generation !== this.#generation) throw new Error("draft_revoked");
    const record = parseSnapshot(snap, login);
    const sameRevision = snap.revision === this.#revision;
    const unchanged = sameRevision && snap.record === this.#saved;
    const committed = !sameRevision && snap.revision !== null &&
      (this.#uncertain?.first === snap.record || this.#uncertain?.last === snap.record);
    if (!unchanged && !committed && !loadSaved) throw new PrivateComposerConflict("draft_conflict");
    this.#revision = snap.revision;
    this.#saved = this.#wanted = snap.record;
    this.#blocked = false;
    // An unchanged read does not rule out a write that is still on its way.
    // Keep its expected revision fenced, even if the next edit clears the slot.
    if (!sameRevision) this.#uncertain = null;
    return record;
  }

  revoke() {
    this.#generation++;
    this.#login = this.#saved = this.#wanted = this.#revision = null;
    this.#flight = null;
    this.#blocked = false;
    this.#uncertain = null;
  }
  async save(text: string, revision: number, operation: InteractivePendingTurn | null): Promise<void> {
    const login = this.#login;
    if (login === null) throw new Error("draft_unopened");
    if (this.#blocked) throw new Error("draft_recheck_required");
    if (text.length > maxRecordBytes) throw new PrivateComposerRecordTooLarge("private_draft_too_large");
    const pending = operation === null || operation.state === "accepted" ? null : { ...operation, state: "unknown" };
    const record = text === "" && pending === null ? null : JSON.stringify({ text, revision, pending });
    if (record !== null && (record.length > maxRecordBytes ||
      (record.length * 3 > maxRecordBytes && encoder.encode(record).byteLength > maxRecordBytes)))
      throw new PrivateComposerRecordTooLarge("private_draft_too_large");
    this.#wanted = record;
    const generation = this.#generation;
    while (this.#wanted !== this.#saved || this.#flight !== null || this.#uncertain !== null) {
      if (!this.#flight) {
        const record = this.#wanted;
        const expected = this.#revision;
        const flight = this.port.replace(login, expected, record).then(next => {
          if (generation !== this.#generation) throw new Error("draft_revoked");
          if (typeof next?.revision !== "string" || !revisionToken.test(next.revision) || next.revision === expected)
            throw new Error("draft_replace_receipt_invalid");
          this.#revision = next.revision;
          this.#saved = record;
          this.#uncertain = null;
        }).catch((error: unknown) => {
          if (generation === this.#generation) {
            this.#blocked = true;
            // A definite CAS refusal did not apply this attempt. Retain the
            // first and most recent unknown attempts against this revision.
            if (!(error instanceof DesktopRuntimeError && error.code === "desktop.private_composer_conflict"))
              this.#uncertain = { first: this.#uncertain === null ? record : this.#uncertain.first, last: record };
          }
          throw error;
        }).finally(() => {
          if (generation === this.#generation) this.#flight = null;
          writes.delete(flight);
        });
        this.#flight = flight;
        writes.add(flight);
      }
      await this.#flight;
      if (generation !== this.#generation) throw new Error("draft_revoked");
    }
  }
}
