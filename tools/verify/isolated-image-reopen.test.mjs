import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { publishImage, readImageAfterReopen } from "./isolated-image-reopen.mjs";

async function fixture(t, { visitor = false, unknownPublish = false, badUrl = false, changedReceipt = false } = {}) {
  const root = await mkdtemp(join(tmpdir(), "yichen-image-readback-"));
  t.after(() => rm(root, { recursive: true }));
  const png = Buffer.from("89504e470d0a1a0a00000000", "hex");
  const digest = createHash("sha256").update(png).digest("hex");
  const media = { version: 1, sha256: digest, byte_length: png.length, mime_type: "image/png" };
  const identity = { person_id: "person", device_id: "device", personal_workspace_id: "workspace", session_kind: "formal_device" };
  const context = { report: { initial_data_empty: true, identity }, paths: { inputs: root }, owned: { row: { pid: 101 } }, persist: async () => {} };
  const calls = []; let accepted;
  const ports = {
    createSyntheticPng: async () => png,
    consumePreview: async () => ({ sha256: digest, byte_length: png.length, natural_width: 128, natural_height: 96 }),
    call: async (_name, command, payload) => {
      calls.push(command === "conversation.personal.invoke" ? payload.action : command);
      if (command === "identity.auth_status") return { phase: "authenticated", ...identity };
      if (command === "system_file_picker.register") return { status: "selected", items: [{ item_ref: "owned-item" }] };
      if (command === "beichen.conversation_image_prepare") return { version: 1, attachments: [{ media_ref: media }] };
      if (["system_file_picker.release", "beichen.conversation_attachment_preview_release"].includes(command)) return {};
      if (command === "beichen.conversation_media_preview_open") return { preview_id: "preview-original", size_bytes: png.length,
        mime_type: "image/png", url: badUrl ? "https://example.org/private" : "http://yichen-attachment.localhost/preview-original" };
      assert.equal(command, "conversation.personal.invoke");
      let data;
      if (payload.action === "personal.context") data = { workspace_id: "workspace", binding_fence: { epoch: 1 }, native_author: { actor_kind: "human", actor_id: "self", source_device_id: "device" } };
      else if (payload.action === "pdi.directory") data = { contacts: visitor ? [{}] : [], public_conversation_id: "public" };
      else if (payload.action === "pdi.participants") data = { participants: [{ participant: { actor_kind: "human", actor_id: "self" } }], next_cursor: null };
      else if (payload.action === "pdi.content_publish_v1") {
        if (unknownPublish) throw Error("transport unknown");
        accepted = { status: "published", mutation_id: payload.arguments.mutation_id, request_fingerprint: "fingerprint",
          message: { message: { message_id: "message", conversation_id: "public" }, content: payload.arguments.content } };
        data = structuredClone(accepted);
      } else if (payload.action === "pdi.content_receipt_v1") data = { ...structuredClone(accepted), ...(changedReceipt ? { status: "changed" } : {}) };
      else throw Error("unexpected action");
      return { content_id: "conversation.personal", action: payload.action, data };
    },
  };
  const reopened = () => {
    context.owned.row.pid = 202;
    context.report.app_reopen = { reopen: { status: "passed", original_normal_exit_confirmed: true,
      original_process: { pid: 101 }, old_output_completion: { complete: true, child_exit: { code: 0 } } } };
  };
  return { context, ports, calls, reopened };
}

test("one publication survives a proven process change and is consumed without replay", async t => {
  const f = await fixture(t);
  await publishImage(f.context, f.ports); f.reopened();
  const result = await readImageAfterReopen(f.context, f.ports);
  assert.equal(result.status, "passed_cross_process_consumer");
  assert.equal(f.calls.filter(value => value === "pdi.content_publish_v1").length, 1);
  assert.equal(f.calls.filter(value => value === "pdi.content_receipt_v1").length, 1);
  await assert.rejects(readImageAfterReopen(f.context, f.ports), /actual_owned_reopen_required/);
});

test("external members refuse before image creation or publication", async t => {
  const f = await fixture(t, { visitor: true });
  await assert.rejects(publishImage(f.context, f.ports), /external_members/);
  assert.ok(!f.calls.includes("system_file_picker.register"));
});

test("unknown publication stays held and cannot be repeated", async t => {
  const f = await fixture(t, { unknownPublish: true });
  await assert.rejects(publishImage(f.context, f.ports), /transport unknown/);
  assert.equal(f.context.ownerHold, true);
  await assert.rejects(publishImage(f.context, f.ports), /fresh_unconfigured_context/);
  assert.equal(f.calls.filter(value => value === "pdi.content_publish_v1").length, 1);
});

test("page reload alone cannot stand in for process restart", async t => {
  const f = await fixture(t); await publishImage(f.context, f.ports);
  await assert.rejects(readImageAfterReopen(f.context, f.ports), /actual_owned_reopen_required/);
  assert.ok(!f.calls.includes("pdi.content_receipt_v1"));
});

for (const kind of ["badUrl", "changedReceipt"]) test(`refuses ${kind} instead of fetching or republishing`, async t => {
  const f = await fixture(t, { [kind]: true }); await publishImage(f.context, f.ports); f.reopened();
  let consumed = false; f.ports.consumePreview = async () => { consumed = true; throw Error("must not consume"); };
  await assert.rejects(readImageAfterReopen(f.context, f.ports));
  assert.equal(consumed, false);
  assert.equal(f.context.ownerHold, true);
  assert.equal(f.calls.filter(value => value === "pdi.content_publish_v1").length, 1);
});
