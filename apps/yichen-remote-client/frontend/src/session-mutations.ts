import { RemoteMutationKeyLease } from "../../../yichen-desktop-ui/src/platform/remote-mutation-key-lease.js";
import type { Selection } from "./native.js";

export type MutationStatus = "sending" | "unknown" | "failed" | "conflict";
export type MutationCategory = "conversation" | "forum" | "files";
export interface MutationItem { readonly id: number; readonly label: string; readonly category: MutationCategory; readonly status: MutationStatus; readonly error?: unknown }
export interface MutationSnapshot { readonly items: readonly MutationItem[]; readonly commitRevision: number }
export type ForumDraftTarget = Readonly<{ kind: "board"; boardId: string } | { kind: "thread"; boardId: string; threadId: string }>;
export type ForumDraft = Readonly<{ target: ForumDraftTarget; title: string; body: string;
  replyToPostId: string | null }>;
interface Entry { item: MutationItem; readonly scope: string; readonly execute: (lease: RemoteMutationKeyLease) => Promise<unknown>;
  readonly lease: RemoteMutationKeyLease; readonly forumDraft?: ForumDraft; uncertain: boolean }
const EMPTY: MutationSnapshot = Object.freeze({ items: Object.freeze([]), commitRevision: 0 });
const MAX_INTENTS = 64;
const MAX_DRAFTS = 64;

export function selectionKey(selection: Selection): string {
  return JSON.stringify([selection.scope_epoch, selection.workspace_id, selection.source_revision]);
}

function forumDraftKey(scope: string, target: ForumDraftTarget): string {
  return JSON.stringify([scope, target.kind, target.boardId, target.kind === "thread" ? target.threadId : null]);
}

const PRE_SEND_ERRORS = new Set(["remote.request_context_changed", "remote.control_busy", "remote.capability_forbidden",
  "remote.content_unavailable", "client.conversation_arguments_invalid", "client.forum_arguments_invalid", "client.offline",
  "server.account_login_required", "server.membership_required"]);

/** Session-local request ownership is outside view mounting; this is not a task queue or restart store. */
export class SessionMutationIntents {
  readonly #entries = new Map<number, Entry>();
  readonly #snapshots = new Map<string, MutationSnapshot>();
  readonly #listeners = new Map<string, Set<() => void>>();
  readonly #drafts = new Map<string, string>();
  readonly #forumDrafts = new Map<string, ForumDraft>();
  readonly #createLease: () => RemoteMutationKeyLease;
  #scopes = new Set<string>();
  #next = 1;

  constructor(createLease: () => RemoteMutationKeyLease = () => new RemoteMutationKeyLease()) { this.#createLease = createLease; }

  select(scopes: readonly Selection[]): void {
    this.#scopes = new Set(scopes.map(selectionKey));
    for (const [id, entry] of this.#entries) if (!this.#scopes.has(entry.scope)) this.#entries.delete(id);
    for (const scope of this.#snapshots.keys()) if (!this.#scopes.has(scope)) { this.#snapshots.delete(scope); this.#notify(scope); }
    for (const key of this.#drafts.keys()) if (!this.#scopes.has(JSON.parse(key)[0] as string)) this.#drafts.delete(key);
    for (const key of this.#forumDrafts.keys()) if (!this.#scopes.has(JSON.parse(key)[0] as string)) this.#forumDrafts.delete(key);
  }

  snapshot(scope: string): MutationSnapshot { return this.#snapshots.get(scope) ?? EMPTY; }
  subscribe(scope: string, listener: () => void): () => void {
    const listeners = this.#listeners.get(scope) ?? new Set(); listeners.add(listener); this.#listeners.set(scope, listeners);
    return () => { listeners.delete(listener); if (!listeners.size) this.#listeners.delete(scope); };
  }

  draft(scope: string, target: string): string { return this.#drafts.get(JSON.stringify([scope, target])) ?? ""; }
  setDraft(scope: string, target: string, draft: string): void {
    if (!this.#scopes.has(scope)) return;
    const key = JSON.stringify([scope, target]);
    if (!draft.length) { this.#drafts.delete(key); return; }
    if (draft.length > 32_000 || (!this.#drafts.has(key) && this.#draftCount() >= MAX_DRAFTS)) throw "client.draft_limit";
    this.#drafts.set(key, draft);
  }

  forumDraft(scope: string, target: ForumDraftTarget): ForumDraft | null {
    return this.#scopes.has(scope) ? this.#forumDrafts.get(forumDraftKey(scope, target)) ?? null : null;
  }

  setForumDraft(scope: string, draft: ForumDraft): void {
    if (!this.#scopes.has(scope)) throw "remote.request_context_changed";
    const key = forumDraftKey(scope, draft.target);
    if (!draft.title && !draft.body && draft.replyToPostId === null) this.#forumDrafts.delete(key);
    else {
      if (draft.title.length > 120 || draft.body.length > 20_000 || (!this.#forumDrafts.has(key) && this.#draftCount() >= MAX_DRAFTS))
        throw "client.draft_limit";
      this.#forumDrafts.set(key, Object.freeze({ ...draft, target: Object.freeze({ ...draft.target }) }));
    }
    this.#publish(scope, false);
  }

  submitForum(scope: string, draft: ForumDraft, label: string,
    execute: (lease: RemoteMutationKeyLease) => Promise<unknown>): number {
    if (this.forumDraft(scope, draft.target) !== draft) throw "remote.request_context_changed";
    return this.#submit(scope, "forum", label, execute, draft);
  }

  restoreForumDraft(scope: string, id: number): ForumDraftTarget {
    const entry = this.#entries.get(id);
    if (!entry || entry.scope !== scope || !this.#current(entry)) throw "remote.request_context_changed";
    const draft = entry.forumDraft;
    if (draft === undefined || entry.item.status !== "failed" || entry.uncertain) throw "remote.control_busy";
    const key = forumDraftKey(scope, draft.target);
    if (this.#forumDrafts.has(key)) throw "client.forum_draft_occupied";
    if (this.#draftCount() >= MAX_DRAFTS) throw "client.draft_limit";
    this.#forumDrafts.set(key, draft);
    this.#entries.delete(id);
    this.#publish(scope, false);
    return draft.target;
  }

  submit(scope: string, category: MutationCategory, label: string,
    execute: (lease: RemoteMutationKeyLease) => Promise<unknown>): number {
    return this.#submit(scope, category, label, execute);
  }

  #submit(scope: string, category: MutationCategory, label: string,
    execute: (lease: RemoteMutationKeyLease) => Promise<unknown>, forumDraft?: ForumDraft): number {
    if (!this.#scopes.has(scope)) throw "remote.request_context_changed";
    if (this.#entries.size >= MAX_INTENTS) throw "client.pending_limit";
    const id = this.#next++;
    const entry: Entry = { scope, item: { id, category, label, status: "sending" }, execute, lease: this.#createLease(),
      uncertain: false, ...(forumDraft === undefined ? {} : { forumDraft }) };
    this.#entries.set(id, entry);
    if (forumDraft !== undefined) this.#forumDrafts.delete(forumDraftKey(scope, forumDraft.target));
    this.#publish(scope, false);
    void this.#execute(entry);
    return id;
  }

  retry(scope: string, id: number): void {
    const entry = this.#entries.get(id);
    if (!entry || entry.scope !== scope || !this.#scopes.has(scope)) throw "remote.request_context_changed";
    if (entry.item.status === "sending") throw "remote.control_busy";
    if (entry.item.status === "conflict") throw "remote.idempotency_conflict";
    entry.item = { ...entry.item, status: "sending", error: undefined }; this.#publish(scope, false);
    void this.#execute(entry);
  }

  dismiss(scope: string, id: number): void {
    const entry = this.#entries.get(id);
    if (!entry || entry.scope !== scope || entry.item.status === "sending"
      || (entry.forumDraft !== undefined && entry.item.status === "unknown")) return;
    this.#entries.delete(id); this.#publish(scope, false);
  }

  async #execute(entry: Entry): Promise<void> {
    try {
      await entry.execute(entry.lease);
      if (!this.#current(entry)) return;
      entry.lease.clear(); this.#entries.delete(entry.item.id); this.#publish(entry.scope, true);
    } catch (error) {
      if (!this.#current(entry)) return;
      const status = error === "remote.idempotency_conflict" ? "conflict"
        : !entry.uncertain && typeof error === "string" && PRE_SEND_ERRORS.has(error) ? "failed" : "unknown";
      if (status === "unknown" && entry.forumDraft !== undefined) entry.uncertain = true;
      entry.item = { ...entry.item, status, error };
      this.#publish(entry.scope, false);
    }
  }

  #current(entry: Entry): boolean { return this.#scopes.has(entry.scope) && this.#entries.get(entry.item.id) === entry; }
  #draftCount(): number { return this.#drafts.size + this.#forumDrafts.size; }
  #publish(scope: string, committed: boolean): void {
    if (!this.#scopes.has(scope)) return;
    this.#snapshots.set(scope, Object.freeze({ items: Object.freeze([...this.#entries.values()].filter((entry) => entry.scope === scope).map((entry) => entry.item)),
      commitRevision: this.snapshot(scope).commitRevision + (committed ? 1 : 0) }));
    this.#notify(scope);
  }
  #notify(scope: string): void { for (const listener of this.#listeners.get(scope) ?? []) listener(); }
}
