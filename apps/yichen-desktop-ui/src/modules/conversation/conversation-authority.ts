import { useMemo, useSyncExternalStore } from "react";
import type { ServerConversationMessage } from "../../../../../.tmp/yichen-contracts/index.js";
import { RemoteMutationKeyLease } from "../../platform/remote-capability-runtime.js";
import { canonicalConversationJson, type ConversationContentAttachmentV1 } from "../../platform/conversation-content.js";
import type { ConversationFileAttachmentV1 } from "../../platform/conversation-media-runtime.js";

export type ConversationReplyTarget = Pick<ServerConversationMessage, "message_id" | "author_display_name" | "body_text"> &
  Readonly<{ binding_fence?: string }>;

type ComposerSnapshot = Readonly<{
  draft: string;
  replyingTo: ConversationReplyTarget | null;
  sending: boolean;
  commitRevision: number;
  attachments: readonly ConversationContentAttachmentV1[];
  files: readonly ConversationFileAttachmentV1[];
}>;

type StateUpdate<T> = T | ((current: T) => T);
const authorities = new WeakMap<
  object,
  Map<string, ConversationThreadAuthority>
>();

/** Business composer ownership is shared; contact selection and scroll stay in each view. */
export class ConversationThreadAuthority {
  readonly #listeners = new Set<() => void>();
  readonly #lease = new RemoteMutationKeyLease();
  #submittedDraft: string | null = null;
  #snapshot: ComposerSnapshot = {
    draft: "",
    replyingTo: null,
    sending: false,
    commitRevision: 0,
    attachments: [],
    files: [],
  };

  snapshot = (): ComposerSnapshot => this.#snapshot;
  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };
  setDraft = (update: StateUpdate<string>): void => {
    const draft =
      typeof update === "function" ? update(this.#snapshot.draft) : update;
    if (draft !== this.#snapshot.draft)
      this.#publish({ ...this.#snapshot, draft });
  };
  setReplyingTo = (
    update: StateUpdate<ConversationReplyTarget | null>,
  ): void => {
    const replyingTo =
      typeof update === "function" ? update(this.#snapshot.replyingTo) : update;
    if (replyingTo !== this.#snapshot.replyingTo)
      this.#publish({ ...this.#snapshot, replyingTo });
  };
  addAttachment = (attachment: ConversationContentAttachmentV1): void => {
    if (this.#snapshot.sending) throw new Error("Conversation is sending");
    if (this.#snapshot.attachments.some((item) => item.media_ref.media_id === attachment.media_ref.media_id)) return;
    if (this.#snapshot.attachments.length >= 4) throw new Error("Conversation image limit reached");
    this.#publish({...this.#snapshot,attachments:[...this.#snapshot.attachments,attachment]});
  };
  removeAttachment = (mediaId: string): void => {
    if (this.#snapshot.sending) return;
    this.#publish({...this.#snapshot,attachments:this.#snapshot.attachments.filter((item) => item.media_ref.media_id !== mediaId)});
  };
  addFiles = (files: readonly ConversationFileAttachmentV1[]): void => {
    if (this.#snapshot.sending) throw new Error("Conversation is sending");
    const selected = [...this.#snapshot.files];
    for (const file of files) {
      if (!selected.some((item) => item.file_ref.file_id === file.file_ref.file_id)) selected.push(file);
    }
    if (selected.length > 4) throw new Error("每条消息最多添加 4 个附件。");
    this.#publish({ ...this.#snapshot, files: selected });
  };
  removeFile = (fileId: string): void => {
    if (this.#snapshot.sending) return;
    this.#publish({ ...this.#snapshot, files: this.#snapshot.files.filter((item) => item.file_ref.file_id !== fileId) });
  };

  beginSend(rendered?: ComposerSnapshot): RemoteMutationKeyLease | null {
    if (this.#snapshot.sending || (rendered && rendered !== this.#snapshot)) return null;
    this.#publish({ ...this.#snapshot, sending: true });
    return this.#lease;
  }

  // Only the original submit claims the draft. Refresh and retry can prove
  // delivery of that mutation, but cannot claim another edit with equal text.
  keyForSubmittedDraft(signature: string): string {
    if (!this.#snapshot.sending) throw new Error("No active draft submission");
    this.#submittedDraft = this.#lease.keyFor(signature);
    return this.#submittedDraft;
  }

  finishDraftAttempt(publishedKey: string | undefined): void {
    if (!this.#snapshot.sending) return;
    if (publishedKey === undefined) this.finishMutation(false);
    else this.#confirmDraft(publishedKey, true);
  }

  reconcileDraft(publishedKey: string): void {
    this.#confirmDraft(publishedKey, false);
  }

  #confirmDraft(key: string, finishing: boolean): void {
    this.#lease.clear(key);
    const ownsDraft = this.#submittedDraft === key;
    if (!finishing && !ownsDraft) return;
    if (ownsDraft) this.#submittedDraft = null;
    this.#publish({
      ...this.#snapshot,
      ...(ownsDraft ? { draft: "", replyingTo: null, attachments: [], files: [] } : {}),
      sending: finishing ? false : this.#snapshot.sending,
      commitRevision: this.#snapshot.commitRevision + 1,
    });
  }

  finishSend(
    accepted: boolean,
    sentDraft: string,
    replyId: string | null,
    sentAttachments?: readonly ConversationContentAttachmentV1[],
    sentFiles?: readonly ConversationFileAttachmentV1[],
  ): void {
    if (!this.#snapshot.sending) return;
    if (accepted) this.#lease.clear();
    this.#publish({
      ...this.#snapshot,
      sending: false,
      attachments: accepted && sentAttachments !== undefined && canonicalConversationJson(this.#snapshot.attachments) === canonicalConversationJson(sentAttachments)
        ? [] : this.#snapshot.attachments,
      files: accepted && sentFiles !== undefined && canonicalConversationJson(this.#snapshot.files) === canonicalConversationJson(sentFiles)
        ? [] : this.#snapshot.files,
      draft:
        accepted && this.#snapshot.draft.trim() === sentDraft
          ? ""
          : this.#snapshot.draft,
      replyingTo:
        accepted && this.#snapshot.replyingTo?.message_id === replyId
          ? null
          : this.#snapshot.replyingTo,
      commitRevision: this.#snapshot.commitRevision + (accepted ? 1 : 0),
    });
  }

  finishMutation(accepted: boolean): void {
    if (!this.#snapshot.sending) return;
    if (accepted) this.#lease.clear();
    this.#publish({
      ...this.#snapshot,
      sending: false,
      commitRevision: this.#snapshot.commitRevision + (accepted ? 1 : 0),
    });
  }

  notifyAcceptedMutation(): void {
    this.#publish({
      ...this.#snapshot,
      commitRevision: this.#snapshot.commitRevision + 1,
    });
  }

  #publish(snapshot: ComposerSnapshot): void {
    const current = this.#snapshot;
    if (current.draft !== snapshot.draft || current.replyingTo !== snapshot.replyingTo ||
        current.attachments !== snapshot.attachments || current.files !== snapshot.files)
      this.#submittedDraft = null;
    this.#snapshot = snapshot;
    for (const listener of this.#listeners) listener();
  }
}

export function conversationThreadAuthority(
  runtime: object,
  workspaceId: string,
  target: string,
): ConversationThreadAuthority {
  let scoped = authorities.get(runtime);
  if (scoped === undefined) {
    scoped = new Map();
    authorities.set(runtime, scoped);
  }
  const key = JSON.stringify([workspaceId, target]);
  let authority = scoped.get(key);
  if (authority === undefined) {
    authority = new ConversationThreadAuthority();
    scoped.set(key, authority);
  }
  return authority;
}

export function useConversationComposer(
  runtime: object,
  workspaceId: string,
  target: string,
) {
  const authority = useMemo(
    () => conversationThreadAuthority(runtime, workspaceId, target),
    [runtime, workspaceId, target],
  );
  const snapshot = useSyncExternalStore(
    authority.subscribe,
    authority.snapshot,
    authority.snapshot,
  );
  return {
    ...snapshot,
    rendered: snapshot,
    authority,
    setDraft: authority.setDraft,
    setReplyingTo: authority.setReplyingTo,
    addAttachment: authority.addAttachment,
    removeAttachment: authority.removeAttachment,
    addFiles: authority.addFiles,
    removeFile: authority.removeFile,
  };
}
