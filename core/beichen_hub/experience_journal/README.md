# M01 Experience Journal

This package owns the append-only record of what Beichen has durably
experienced and the strictly increasing order of committed entries. Committed
sequence values are never reused or reordered; numeric gaps are valid.

The package is deliberately isolated in M01:

- it owns `experience_journal.sqlite3`, its schema, normalization versions,
  receipts, conflict audits, integrity checks, and bounded reads;
- it reuses the existing shared SQLite transaction implementation without
  moving or modifying it;
- it does not import or modify Runtime, Coordinator, Xingshi memory, Prompt,
  tools, connectors, permissions, UI, or the LLM workbench;
- it is not exported from `core.beichen_hub` and has no production caller.

## Future connection register

The following connections remain design records only. They must not be wired
until their owning modules have been approved and completed.

| ID | Future connection | Required boundary |
|---|---|---|
| E01 | M03 input admission | Runtime-state delivery/outbox, idempotent append, receipt before scheduling |
| E02 | M03/UI history | UI projection reconciles from `ExperienceReceipt` |
| E03 | M04/M05 run and attention | Persisted state transitions provide replayable delivery |
| E04 | M11 tools | Journal stores state plus durable T0 evidence reference |
| E05 | M14 outbound | Outbox/feedback transitions are replayable; never infer read state |
| E06 | M08 memory/archive | Consumer-owned projection watermark |
| E07 | M09 cognition | Assimilation entry references formal revision and evidence |
| E08 | M02/M15/M17 | Stable responsibility, automation, and workbench references |
| E09 | M18/M19 host/repair | Host lifecycle, backup, known-good, and repair ownership |
| E10 | M13/M20 governance/UI | Governed reads and permission-filtered projections |

Every cross-database producer must leave a durable replay source or outbox.
Callbacks and in-memory queues are not accepted as delivery proof.

The module-oriented reclassification and the authoritative cross-module status
for E01-E10 are maintained in
`artifacts/reports/BEICHEN_HUB_CROSS_MODULE_INTEGRATION_REGISTER_20260825.md`.
Connections that now fall inside the complete runtime/lifecycle module must be
closed during that module's construction rather than postponed to final system
integration.
