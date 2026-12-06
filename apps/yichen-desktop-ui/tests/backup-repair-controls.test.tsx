import assert from "node:assert/strict";
import test from "node:test";
import { createRef } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { BackupRepairConfirmationDialog } from "../src/components/settings/beichen/backup-repair-controls.js";
import type { RepairProposal } from "../src/platform/xingshi-backup-runtime.js";

function markup(kind: RepairProposal["kind"], actor: string | undefined, reviewed = true, status = "awaiting_confirmation", busy = false, errorCode: string | null = null) {
  const detail: RepairProposal = { proposal_id: "synthetic-proposal", kind, candidate_sha256: "b".repeat(64),
    status, confirmation_required: status === "awaiting_confirmation", repair_attempt_id: "synthetic-attempt" };
  return renderToStaticMarkup(<BackupRepairConfirmationDialog detail={detail} actor={actor} reviewed={reviewed}
    busy={busy} errorCode={errorCode} dialog={createRef<HTMLDialogElement>()} password={createRef<HTMLInputElement>()}
    onClose={() => {}} onReviewed={() => {}} onConfirm={() => {}} />);
}

function confirmAttributes(html: string) {
  const button = [...html.matchAll(/<button\b([^>]*)>(.*?)<\/button>/gs)]
    .find(value => value[2]?.includes("确认此项修补"));
  assert.ok(button, "a pending candidate exposes its actual confirmation button");
  return button[1]!;
}

for (const kind of ["maintenance", "restore", "structure", "memory_restore"] as const) {
  test(`${kind} pending confirmation renders the existing login password control`, () => {
    const html = markup(kind, "native-actor");
    assert.match(html, /当前用户登录密码/);
    assert.match(html, /type="password"[^>]*autoComplete="current-password"[^>]*required/);
    assert.doesNotMatch(confirmAttributes(html), /disabled/);
    assert.match(confirmAttributes(markup(kind, "native-actor", false)), /disabled/);
    assert.match(confirmAttributes(markup(kind, "native-actor", true, "awaiting_confirmation", true)), /disabled/);
  });
}

test("only owner-request kinds require their frozen actor, without blocking restore or fixed structure confirmation", () => {
  for (const kind of ["maintenance", "memory_restore"] as const) assert.match(confirmAttributes(markup(kind, undefined)), /disabled/);
  for (const kind of ["restore", "structure"] as const) assert.doesNotMatch(confirmAttributes(markup(kind, undefined)), /disabled/);
});

test("completed and unknown candidates never render a new password-confirmation action", () => {
  for (const status of ["completed", "unknown", "expired", "source_closed"]) {
    const html = markup("memory_restore", "native-actor", true, status);
    assert.doesNotMatch(html, /type="password"/);
    assert.doesNotMatch(html, /确认此项修补/);
  }
});

test("confirmation failures remain visible inside the open repair dialog", () => {
  const html = markup("maintenance", "native-actor", true, "awaiting_confirmation", false, "xingshi.repair.password_required");
  assert.match(html, /<dialog\b[\s\S]*role="alert"[^>]*>请填写当前用户登录密码后再确认。<\/p>[\s\S]*<\/dialog>/);
  assert.doesNotMatch(confirmAttributes(html), /disabled/);
});
