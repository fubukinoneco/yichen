import { invokeDesktopCommand } from "../../platform/ipc-client.js";
import type { InteractivePendingTurn } from "./interactive-session-state.js";

export type ComposerScope = Readonly<{ person: string; workspace: string; project: string; conversation: string; owner_epoch: number }>;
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
export class PrivateComposerRecordTooLarge extends Error {}

// One writer per retained session state. Never replay a stored operation: a
// restored request is used only by the existing read-only receipt reconciler.
export class PrivateComposer {
  #login: string | null = null;
  #revision: string | null = null;
  #saved: string | null = null;
  #wanted: string | null = null;
  #flight: Promise<void> | null = null;
  #generation = 0;
  constructor(private port: PrivateComposerPort) {}
  async open(): Promise<PrivateRecord | null> {
    const generation = ++this.#generation;
    const snap = await this.port.read();
    if (generation !== this.#generation) throw new Error("draft_revoked");
    const record: PrivateRecord | null = snap.record === null ? null : JSON.parse(snap.record);
    if (record !== null && (typeof record.text !== "string" || !Number.isSafeInteger(record.revision) ||
      (record.pending !== null && (record.pending.state !== "unknown" ||
        !["start", "queue", "steer"].includes(record.pending.command.action))))) throw new Error("draft_invalid");
    this.#login = snap.login;
    this.#revision = snap.revision;
    this.#saved = this.#wanted = snap.record;
    return record;
  }
  revoke() {
    this.#generation++;
    this.#login = this.#saved = this.#wanted = this.#revision = null;
    this.#flight = null;
  }
  async save(text: string, revision: number, operation: InteractivePendingTurn | null): Promise<void> {
    const login = this.#login;
    if (login === null) throw new Error("draft_unopened");
    if (text.length > maxRecordBytes) throw new PrivateComposerRecordTooLarge("private_draft_too_large");
    const pending = operation === null || operation.state === "accepted" ? null : { ...operation, state: "unknown" };
    const record = text === "" && pending === null ? null : JSON.stringify({ text, revision, pending });
    if (record !== null && (record.length > maxRecordBytes ||
      (record.length * 3 > maxRecordBytes && encoder.encode(record).byteLength > maxRecordBytes)))
      throw new PrivateComposerRecordTooLarge("private_draft_too_large");
    this.#wanted = record;
    const generation = this.#generation;
    while (this.#wanted !== this.#saved || this.#flight !== null) {
      if (!this.#flight) {
        const record = this.#wanted;
        const flight = this.port.replace(login, this.#revision, record).then(next => {
          if (generation !== this.#generation) throw new Error("draft_revoked");
          this.#revision = next.revision;
          this.#saved = record;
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
