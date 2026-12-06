# Beichen Responsibility State

This package owns durable work commitments that outlive one `Run`.

## Authority

- `responsibilities` is the current projection for a responsibility.
- `responsibility_revisions`, goals, checkpoints, commands, grants, ledger
  entries, renewal decisions, waits, and Run links are durable history.
- A `Run` remains one execution attempt. A Run terminal status never completes a
  responsibility by itself.
- Notebook, conversation text, tool payloads, memories, and model transcripts
  remain owned by their source modules and are referenced by stable IDs.

## State Rules

- Every mutation uses producer-scoped idempotency and revision comparison.
- One responsibility can have at most one active Run and one active wait.
- Closing a terminal Run releases Run ownership into a durable `paused` state.
  A separate reviewed command must then resume, wait, block, revise, or complete
  the responsibility; a crash between those decisions cannot make it runnable.
- Goal weakening requires an authorization reference and keeps the old goal. Any
  goal revision invalidates the current-checkpoint reference until a checkpoint
  for that exact goal and Run is written.
- Completion requires the latest goal and checkpoint, exact criterion coverage,
  required evidence and user acceptance, no active Run or wait, no unresolved
  effect, and no unsettled budget reservation.
- Effect updates are merged by stable identity. They cannot disappear through an
  omitted checkpoint field, and changing or closing an effect requires observation
  evidence.
- Waiting closes only with the exact wait ID, wait revision, owner, receipt kind,
  subject reference, time boundary, and a stable evidence reference.

## Budget Rules

- Responsibility-backed work uses one cumulative responsibility account; an
  ordinary Run uses one standalone Run account.
- Upgrading a standalone Run uses an adoption receipt: settled usage is added to
  the responsibility account, the old ledger remains readable, and the old
  account cannot reserve or renew again.
- Each Run receives a short grant. Operations reserve before use and then settle,
  release, or remain uncertain.
- An ordinary Run can reserve across its already approved grants within the
  same account. Each reservation keeps its supplied grant reference for audit;
  unused balance is cumulative, not a reset or a new grant. Each dimension
  subtracts settled usage and all open reservations, including uncertain ones.
  Grants cannot exceed the account's hard limits. An uncertain reservation
  prevents combining ordinary Run grants or renewing. Responsibility-backed
  Runs still require the exact grant as well as account balance; managed
  children still use their validated original owner's balance without renewing.
- Actual usage is recorded even when it exceeds the reservation, with the excess
  in the ledger. Cumulative usage beyond the granted balance is also recorded
  in the account's overrun vector and fuses further work until review.
- An uncertain reservation can be reconciled only through the dedicated command
  with durable evidence; ordinary settle and release commands cannot erase it.
- Model/tool counts, active time, retries, proactive contact, tokens, and cost are
  separate dimensions. Context capacity, concurrency ownership, risk approval,
  sandboxing, and credentials are not collapsed into this account.
- Renewal is a request. The deterministic host policy may approve a small segment,
  partially approve, reject, require a user, or fuse on repeated no-progress or
  uncertain effects.
- Responsibility renewal uses durable checkpoint progress. For a standalone
  Run, the settled-usage signature only guards repeated budget reviews without
  new usage; it does not certify task progress. The ordinary runner separately
  checks bounded, owner-returned results and known blockers for repeated work.
  Changing call IDs, timestamps, usage, or the model's progress prose alone
  cannot reset that tool-loop guard.
  Persisted uncertain effects are read by the budget owner, not trusted to a
  request flag.
- The ordinary runner's budget status is advisory. It shows the Run's own
  authorized account balance before reservation and does not grant permission
  or change how the next operation is reviewed.
  Same-Run requeues and matched interaction replies keep loop evidence. Generic
  same-path message handoffs do not prove the same goal and do not copy it.
- Responsibility progress is a lifetime-monotonic fact ledger whose rows retain
  goal-revision provenance. Reusing old evidence, alternating prior effect
  observations, citing old settled-operation subsets, or revising a goal cannot
  make the host signature move backwards.
- A responsibility migrated from the pre-ledger schema keeps its old progress
  signature as an opaque baseline. Before recovery, the service reconstructs a
  manifest of evidence, effect observations, and settled operations already
  covered by that baseline. Replaying one of those facts does not manufacture a
  new progress window; only a fact absent from both the baseline manifest and the
  lifetime ledger extends the signature.

## Recovery And Connection Boundary

- Startup changes interrupted reservations from `reserved` to `uncertain` and
  enumerates runnable, waiting, paused, blocked, mismatched, and damaged records.
- Schema installation and version migration are one transaction. Runtime startup
  validates the complete M02 table and index shapes before the new version becomes
  durable, so a partial or name-only schema fails closed. Runtime-state schema 7
  adds the progress-fact ledger through an explicit schema-6 migration. Schema 8
  adds the pre-ledger fact manifest through an explicit schema-7 migration.
- Legacy manifest hydration is atomic per responsibility and finishes before
  recovery exposes runnable work. A crash leaves that responsibility pending for
  retry; corrupt legacy history marks only that responsibility damaged.
- A damaged responsibility is visible as a damage descriptor and does not hide
  healthy records. Goal, checkpoint history, active wait, active Run link, and
  budget-account ownership are cross-checked before a snapshot is treated as
  healthy or mutable.
- Legacy material only creates migration candidates; it never creates a live
  responsibility automatically.
- This module is currently exposed only through `RuntimeStateService`. Coordinator,
  AgentRunner, input routing, prompts, Notebook, tools, UI, and M01 experience
  journal do not consume it until their own modules are approved.

The approved construction and acceptance record is in
`artifacts/reports/BEICHEN_HUB_M02_RESPONSIBILITY_GOAL_APPROVAL_20260825.md`.

The module-oriented reclassification and the authoritative cross-module status
for R01-R13 are maintained in
`artifacts/reports/BEICHEN_HUB_CROSS_MODULE_INTEGRATION_REGISTER_20260825.md`.
Connections that now fall inside the complete runtime/lifecycle module must be
closed during that module's construction rather than postponed to final system
integration.
