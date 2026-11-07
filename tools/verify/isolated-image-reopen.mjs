import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";

const need = (condition, code) => { if (!condition) throw Error(`isolated_image.${code}`); };
const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const nonce = () => randomBytes(16).toString("hex");

async function scope(context, ports) {
  const auth = await ports.call("identity_auth_status", "identity.auth_status", {}, { readonly: true });
  need(auth?.phase === "authenticated" && ["person_id", "device_id", "personal_workspace_id", "session_kind"]
    .every(key => auth[key] === context.report.identity[key]), "normal_original_identity_required");
  const pdi = async (action, args = {}, mutation = false) => {
    const result = await ports.call("personal_conversation_invoke", "conversation.personal.invoke", {
      workspace_id: auth.personal_workspace_id, content_id: "conversation.personal", action,
      effect: mutation ? "mutation" : "read_only", ...(mutation ? { idempotency_key: args.mutation_id } : {}), arguments: args,
    }, { readonly: !mutation });
    need(result?.content_id === "conversation.personal" && result.action === action, "pdi_response_binding_changed");
    return result.data;
  };
  const current = await pdi("personal.context");
  need(current?.workspace_id === auth.personal_workspace_id && current.native_author?.actor_kind === "human"
    && current.native_author.source_device_id === auth.device_id, "personal_context_not_owned");
  return { auth, current, pdi, expected_binding: current.binding_fence };
}

export async function publishImage(context, ports) {
  need(context.report.initial_data_empty === true && !context.report.image_reopen && !context.closed
    && !context.unknown && !context.ownerHold && !context.paidHold && !context.configured, "fresh_unconfigured_context_required");
  const record = context.report.image_reopen = { status: "checking", publish_attempts: 0, seed_replays: 0,
    model_dispatches: 0, os_picker_claimed: false, ui_render_claimed: false, original_pid: context.owned.row.pid };
  await context.persist();
  try {
    const { current, expected_binding, pdi } = await scope(context, ports);
    const directory = await pdi("pdi.directory", { cursor: null, limit: 40, expected_binding });
    const participants = await pdi("pdi.participants", { expected_binding });
    need(Array.isArray(directory?.contacts) && directory.contacts.length === 0 && participants?.next_cursor === null
      && participants.participants?.length === 1 && participants.participants[0].participant.actor_kind === "human"
      && participants.participants[0].participant.actor_id === current.native_author.actor_id, "external_members_or_unproven_scope");
    const source = join(context.paths.inputs, "image-reopen.png");
    const bytes = await ports.createSyntheticPng();
    need(Buffer.isBuffer(bytes) && bytes.length <= 1024 * 1024 && bytes.subarray(0, 8).toString("hex") === "89504e470d0a1a0a", "synthetic_png_invalid");
    await writeFile(source, bytes, { flag: "wx" });
    record.source = { path: source, sha256: hash(bytes), byte_length: bytes.length };
    const selection = await ports.call("system_file_picker_register", "system_file_picker.register", { component_scope: null,
      request: { request_id: `image-reopen-${nonce()}`, mode: "files", multiple: false, recursive: false,
        title: "Synthetic image continuity", filters: [{ name: "PNG", extensions: ["png"] }], purpose: "conversation.image_prepare" },
      selected_paths: [source] });
    need(selection?.status === "selected" && selection.items?.length === 1, "registered_selection_invalid");
    const item_refs = selection.items.map(item => item.item_ref);
    const prepared = await ports.call("beichen_conversation_image_prepare", "beichen.conversation_image_prepare", { item_refs });
    need(prepared?.version === 1 && prepared.attachments?.length === 1, "image_prepare_invalid");
    await ports.call("system_file_picker_release", "system_file_picker.release", { component_scope: null, item_refs });
    need(prepared.attachments[0].media_ref?.sha256 === record.source.sha256, "prepared_image_bytes_changed");
    const content = { version: 1, parts: [{ kind: "attachment", part_id: nonce(), attachment: prepared.attachments[0] }] };
    record.mutation_id = nonce(); record.conversation_id = directory.public_conversation_id; record.content = content;
    record.publish_attempts = 1; record.status = "publication_attempted"; await context.persist();
    record.receipt = await pdi("pdi.content_publish_v1", { expected_binding, conversation_id: record.conversation_id,
      mutation_id: record.mutation_id, content }, true);
    need(record.receipt?.status === "published" && record.receipt.mutation_id === record.mutation_id
      && record.receipt.message?.message?.conversation_id === record.conversation_id, "publication_not_confirmed_no_replay");
    assert.deepEqual(record.receipt.message.content, content);
    record.status = "published";
    return { status: record.status, publish_attempts: 1, image_sha256: record.source.sha256, model_dispatches: 0 };
  } catch (error) {
    record.status = "failed_no_replay"; context.ownerHold = true; throw error;
  } finally { await context.persist(); }
}

export async function readImageAfterReopen(context, ports) {
  const record = context.report.image_reopen, reopen = context.report.app_reopen?.reopen;
  need(record?.status === "published" && record.publish_attempts === 1 && !record.read_attempted
    && reopen?.status === "passed" && reopen.original_normal_exit_confirmed === true
    && reopen.old_output_completion?.complete === true && reopen.old_output_completion.child_exit?.code === 0
    && reopen.original_process?.pid === record.original_pid && context.owned.row.pid !== record.original_pid,
  "actual_owned_reopen_required");
  record.read_attempted = true; await context.persist();
  try {
    const { auth, pdi, expected_binding } = await scope(context, ports);
    const receipt = await pdi("pdi.content_receipt_v1", { expected_binding, mutation_id: record.mutation_id,
      request_fingerprint: record.receipt.request_fingerprint });
    assert.deepEqual(receipt, record.receipt, "Original accepted receipt changed; do not republish it");
    const media_ref = receipt.message.content.parts[0].attachment.media_ref;
    const preview = await ports.call("beichen_conversation_media_preview_open", "beichen.conversation_media_preview_open", {
      workspace_id: auth.personal_workspace_id, scope: "personal", conversation_id: record.conversation_id,
      message_id: receipt.message.message.message_id, media_ref,
    });
    need(typeof preview?.url === "string" && typeof preview.preview_id === "string", "native_preview_missing");
    const url = new URL(preview.url);
    need(/^preview-[A-Za-z0-9_-]+$/.test(preview.preview_id) && preview.size_bytes === media_ref.byte_length
      && preview.mime_type === media_ref.mime_type && url.pathname === `/${preview.preview_id}`
      && !url.port && !url.username && !url.password && !url.search && !url.hash
      && (url.protocol === "yichen-attachment:" && url.hostname === "localhost"
        || url.protocol === "http:" && url.hostname === "yichen-attachment.localhost"), "native_preview_scope_invalid");
    record.preview = await ports.consumePreview(preview.url);
    need(record.preview.sha256 === record.source.sha256 && record.preview.byte_length === record.source.byte_length
      && record.preview.natural_width === 128 && record.preview.natural_height === 96, "reopened_consumer_bytes_or_decode_changed");
    await ports.call("beichen_conversation_attachment_preview_release", "beichen.conversation_attachment_preview_release", { preview_id: preview.preview_id });
    need(hash(await readFile(record.source.path)) === record.source.sha256, "synthetic_source_changed");
    record.status = "passed_cross_process_consumer"; record.new_pid = context.owned.row.pid;
    record.original_receipt_unchanged = true; record.actual_image_decode = true;
    return { status: record.status, original_pid: record.original_pid, new_pid: record.new_pid,
      original_receipt_unchanged: true, publication_replays: 0, native_preview_and_decode: true,
      conversation_layout_or_subjective_image_quality_claimed: false };
  } catch (error) { record.status = "read_failed_no_replay"; context.ownerHold = true; throw error; }
  finally { await context.persist(); }
}
