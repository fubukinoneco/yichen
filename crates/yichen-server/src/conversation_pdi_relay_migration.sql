-- Extend the original issued/receipt ledgers; historical v2 rows stay v2.
ALTER TABLE yichen_server.conversation_guest_ai_deliveries
    ADD COLUMN relay_version smallint NOT NULL DEFAULT 2 CHECK (relay_version IN (2,3)),
    ADD COLUMN issued_snapshot_json text,
    ADD CONSTRAINT pdi_issued_snapshot_required CHECK (
        (relay_version=2 AND issued_snapshot_json IS NULL)
        OR (relay_version=3 AND issued_snapshot_json IS NOT NULL
            AND octet_length(issued_snapshot_json) BETWEEN 1 AND 65536));
ALTER TABLE yichen_server.conversation_guest_ai_reply_receipts
    ADD COLUMN relay_version smallint NOT NULL DEFAULT 2 CHECK (relay_version IN (2,3));
ALTER TABLE yichen_server.conversation_settings
    ADD COLUMN pdi_server_exposed boolean NOT NULL DEFAULT false;
ALTER TABLE yichen_server.conversation_messages
    ADD COLUMN pdi_author_origin_json text CHECK (
        pdi_author_origin_json IS NULL OR octet_length(pdi_author_origin_json) BETWEEN 1 AND 8192);

CREATE OR REPLACE FUNCTION yichen_server.validate_conversation_message_snapshot() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE scope_type text;
DECLARE actor yichen_server.conversation_actors%ROWTYPE;
BEGIN
    SELECT scope_kind INTO STRICT scope_type FROM yichen_server.conversation_scopes WHERE workspace_id=NEW.workspace_id;
    SELECT * INTO STRICT actor FROM yichen_server.conversation_actors
        WHERE workspace_id=NEW.workspace_id AND actor_id=NEW.author_member_id;
    IF NEW.author_kind IS NULL THEN NEW.author_kind:=actor.actor_kind; END IF;
    IF NEW.author_kind<>actor.actor_kind THEN RAISE EXCEPTION 'conversation author kind mismatch'; END IF;
    IF scope_type='server' THEN
        IF NEW.author_role_id IS NULL OR NEW.author_role_label IS NULL OR NEW.author_role_kind IS NULL THEN
            RAISE EXCEPTION 'server conversation requires original role snapshot';
        END IF;
    ELSIF NEW.author_role_id IS NOT NULL OR NEW.author_role_label IS NOT NULL OR NEW.author_role_kind IS NOT NULL THEN
        RAISE EXCEPTION 'personal conversation cannot borrow Server roles';
    END IF;
    IF scope_type='personal' OR actor.native_principal_id IS NOT NULL THEN
        IF NEW.author_native_principal_id IS DISTINCT FROM actor.native_principal_id
            OR NEW.author_source_device_id IS DISTINCT FROM actor.native_device_id
            OR NEW.author_source_workspace_id IS DISTINCT FROM actor.native_source_workspace_id THEN
            RAISE EXCEPTION 'native conversation author snapshot mismatch';
        END IF;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION yichen_server.pdi_frozen_evidence_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_TABLE_NAME='conversation_messages' THEN
        IF NEW.pdi_author_origin_json IS DISTINCT FROM OLD.pdi_author_origin_json THEN
            RAISE EXCEPTION 'native author evidence is immutable';
        END IF;
    ELSIF NEW.relay_version IS DISTINCT FROM OLD.relay_version
        OR NEW.issued_snapshot_json IS DISTINCT FROM OLD.issued_snapshot_json THEN
        RAISE EXCEPTION 'issued relay evidence is immutable';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER pdi_message_origin_immutable BEFORE UPDATE ON yichen_server.conversation_messages
    FOR EACH ROW EXECUTE FUNCTION yichen_server.pdi_frozen_evidence_immutable();
CREATE TRIGGER pdi_issued_snapshot_immutable BEFORE UPDATE ON yichen_server.conversation_guest_ai_deliveries
    FOR EACH ROW EXECUTE FUNCTION yichen_server.pdi_frozen_evidence_immutable();

-- Reuse the original directory/direct/group actor view. Native AI rows are
-- scoped software projections, not Server members or authorization roles.
CREATE OR REPLACE VIEW yichen_server.conversation_actor_profiles AS
SELECT m.workspace_id,m.member_id AS actor_id,m.display_name,m.primary_role_id AS role_id,
       r.display_name AS role_label,m.status='active' AS enabled
FROM yichen_server.members m JOIN yichen_server.server_roles r
    ON r.workspace_id=m.workspace_id AND r.role_id=m.primary_role_id
UNION ALL
SELECT f.workspace_id,f.actor_id,f.display_name,'framework','Beichen',e.enabled
FROM yichen_server.framework_connector f JOIN yichen_server.workspace_content_exports e
    ON e.workspace_id=f.workspace_id AND e.content_id='server.beichen_chat' WHERE f.actor_id IS NOT NULL
UNION ALL
SELECT g.workspace_id,g.actor_id,g.display_name,'guest_framework','Guest Beichen',g.enabled AND m.status='active'
FROM yichen_server.conversation_guest_ai g JOIN yichen_server.members m
    ON m.workspace_id=g.workspace_id AND m.member_id=g.owner_member_id
UNION ALL
SELECT a.workspace_id,a.actor_id,p.display_name,'guest_framework','Guest Beichen',
       p.accepting AND c.pdi_server_exposed
FROM yichen_server.conversation_actors a
JOIN yichen_server.conversation_scopes s ON s.workspace_id=a.workspace_id AND s.scope_kind='server'
JOIN yichen_server.conversation_native_profiles p ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
JOIN yichen_server.conversation_settings c ON c.workspace_id=a.workspace_id
WHERE a.actor_kind='ai' AND a.member_id IS NULL AND a.native_principal_id=a.actor_id;
