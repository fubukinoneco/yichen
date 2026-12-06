ALTER TABLE beichen_governance.governance_state
    ADD COLUMN tool_auto_approve boolean NOT NULL DEFAULT false;

ALTER TABLE beichen_governance.governance_override_events
    DROP CONSTRAINT governance_override_events_action_kind_check,
    ADD CONSTRAINT governance_override_events_action_kind_check
        CHECK (action_kind IN (
            'set_beichen_core_enabled', 'force_add_external_core_admin', 'set_tool_auto_approve'
        ));
