ALTER TABLE beichen_governance.governance_apply_receipts
    ADD COLUMN failure_code text,
    ADD CONSTRAINT governance_apply_receipts_failure_code_check CHECK (
        failure_code IS NULL OR (
            outcome = 'failed' AND failure_code IN (
                'beichen.governance.persona.base_revision_mismatch',
                'beichen.governance.active_work_mode_delete_forbidden',
                'beichen.governance.persona.active_work_modes_change_forbidden',
                'beichen.governance.persona.capability_switch_change_forbidden',
                'beichen.governance.candidate_integrity_mismatch',
                'beichen.governance.content_apply_unavailable',
                'beichen.governance.persona_fence_release_failed',
                'beichen.governance.content_apply_failed'
            )
        )
    );
