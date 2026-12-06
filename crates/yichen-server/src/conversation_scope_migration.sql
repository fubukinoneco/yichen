CREATE TABLE yichen_server.conversation_scopes (
    workspace_id character(32) PRIMARY KEY CHECK (workspace_id ~ '^[a-f0-9]{32}$'),
    scope_kind text NOT NULL CHECK (scope_kind IN ('server', 'personal')),
    server_workspace_id character(32) UNIQUE
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    host_person_id character(64),
    host_device_id character(32),
    host_source_workspace_id text,
    host_database_binding text,
    directory_revision bigint NOT NULL DEFAULT 1 CHECK (directory_revision > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    CHECK ((scope_kind = 'server' AND server_workspace_id IS NOT NULL AND server_workspace_id = workspace_id
            AND host_person_id IS NULL AND host_device_id IS NULL
            AND host_source_workspace_id IS NULL AND host_database_binding IS NULL)
        OR (scope_kind = 'personal' AND server_workspace_id IS NULL
            AND host_person_id IS NOT NULL AND host_device_id IS NOT NULL
            AND host_source_workspace_id IS NOT NULL AND host_database_binding IS NOT NULL
            AND host_person_id ~ '^[a-f0-9]{64}$' AND host_device_id ~ '^[a-f0-9]{32}$'
            AND char_length(host_source_workspace_id) BETWEEN 1 AND 512
            AND char_length(host_database_binding) BETWEEN 1 AND 512))
);
CREATE UNIQUE INDEX conversation_personal_host_binding_unique
    ON yichen_server.conversation_scopes(
        host_person_id, host_device_id, host_source_workspace_id, host_database_binding)
    WHERE scope_kind = 'personal';
INSERT INTO yichen_server.conversation_scopes
    (workspace_id, scope_kind, server_workspace_id, created_at_unix_ms)
SELECT workspace_id, 'server', workspace_id, created_at_unix_ms
FROM yichen_server.workspaces;
CREATE FUNCTION yichen_server.register_server_conversation_scope() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO yichen_server.conversation_scopes
        (workspace_id, scope_kind, server_workspace_id, created_at_unix_ms)
    VALUES (NEW.workspace_id, 'server', NEW.workspace_id, NEW.created_at_unix_ms);
    RETURN NEW;
END;
$$;
CREATE TRIGGER register_server_conversation_scope AFTER INSERT ON yichen_server.workspaces
FOR EACH ROW EXECUTE FUNCTION yichen_server.register_server_conversation_scope();
-- Retire conversations before legacy member cascades encounter actor/message
-- RESTRICT links. The predicate cannot select a Personal scope.
CREATE FUNCTION yichen_server.retire_server_conversation_scope() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM yichen_server.conversation_group_members WHERE workspace_id = OLD.workspace_id;
    DELETE FROM yichen_server.conversation_groups WHERE workspace_id = OLD.workspace_id;
    DELETE FROM yichen_server.conversation_guest_ai_deliveries WHERE workspace_id = OLD.workspace_id;
    DELETE FROM yichen_server.conversation_guest_ai_accepted_threads WHERE workspace_id = OLD.workspace_id;
    DELETE FROM yichen_server.conversation_guest_ai_reply_receipts WHERE workspace_id = OLD.workspace_id;
    DELETE FROM yichen_server.framework_reply_receipts WHERE workspace_id = OLD.workspace_id;
    DELETE FROM yichen_server.conversation_mutation_receipts WHERE workspace_id = OLD.workspace_id;
    DELETE FROM yichen_server.conversation_messages WHERE workspace_id = OLD.workspace_id;
    DELETE FROM yichen_server.conversation_threads WHERE workspace_id = OLD.workspace_id;
    DELETE FROM yichen_server.conversation_scopes
    WHERE scope_kind = 'server' AND server_workspace_id = OLD.workspace_id;
    RETURN OLD;
END;
$$;
CREATE TRIGGER retire_server_conversation_scope BEFORE DELETE ON yichen_server.workspaces
FOR EACH ROW EXECUTE FUNCTION yichen_server.retire_server_conversation_scope();

-- Only conversation ownership moves. Files, rooms, members and roles retain
-- their original workspace foreign keys and authority.
DO $$
DECLARE relation_name text;
BEGIN
    FOREACH relation_name IN ARRAY ARRAY[
        'conversation_workspace_sequences', 'conversation_threads', 'conversation_messages',
        'conversation_read_cursors', 'conversation_presence', 'conversation_settings',
        'conversation_actors', 'framework_connector', 'framework_reply_receipts',
        'conversation_guest_ai']
    LOOP
        EXECUTE format('ALTER TABLE yichen_server.%I DROP CONSTRAINT %I',
            relation_name, relation_name || '_workspace_id_fkey');
        EXECUTE format('ALTER TABLE yichen_server.%I ADD CONSTRAINT %I FOREIGN KEY (workspace_id) REFERENCES yichen_server.conversation_scopes(workspace_id) ON DELETE CASCADE',
            relation_name, relation_name || '_workspace_id_fkey');
    END LOOP;
END;
$$;
ALTER TABLE yichen_server.conversation_read_cursors
    DROP CONSTRAINT conversation_read_cursors_workspace_id_member_id_fkey,
    ADD FOREIGN KEY (workspace_id, member_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE;
ALTER TABLE yichen_server.conversation_presence
    DROP CONSTRAINT conversation_presence_workspace_id_member_id_fkey,
    ADD FOREIGN KEY (workspace_id, member_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE;
ALTER TABLE yichen_server.conversation_groups
    DROP CONSTRAINT conversation_groups_workspace_id_creator_member_id_fkey,
    ADD FOREIGN KEY (workspace_id, creator_member_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE RESTRICT;

ALTER TABLE yichen_server.conversation_actors
    ADD COLUMN actor_kind text,
    ADD COLUMN native_person_id character(64),
    ADD COLUMN native_device_id character(32),
    ADD COLUMN native_source_workspace_id text,
    ADD COLUMN native_principal_id text;
UPDATE yichen_server.conversation_actors
SET actor_kind = CASE WHEN member_id IS NULL THEN 'ai' ELSE 'human' END;
ALTER TABLE yichen_server.conversation_actors
    ALTER COLUMN actor_kind SET NOT NULL,
    ADD CONSTRAINT conversation_actor_kind_valid CHECK (actor_kind IN ('human', 'ai')),
    ADD CONSTRAINT conversation_actor_native_binding_valid CHECK (
        (native_person_id IS NULL AND native_device_id IS NULL
            AND native_source_workspace_id IS NULL AND native_principal_id IS NULL)
        OR (native_person_id ~ '^[a-f0-9]{64}$' AND native_device_id ~ '^[a-f0-9]{32}$'
            AND native_person_id IS NOT NULL AND native_device_id IS NOT NULL
            AND native_source_workspace_id IS NOT NULL AND native_principal_id IS NOT NULL
            AND char_length(native_source_workspace_id) BETWEEN 1 AND 512
            AND ((actor_kind = 'human' AND native_principal_id ~ '^[a-f0-9]{64}$')
                OR (actor_kind = 'ai' AND native_principal_id = actor_id)))
    );
CREATE UNIQUE INDEX conversation_native_actor_binding_unique
    ON yichen_server.conversation_actors(workspace_id, actor_kind, native_person_id,
        native_device_id, native_source_workspace_id, native_principal_id)
    WHERE native_principal_id IS NOT NULL;
CREATE UNIQUE INDEX conversation_native_ai_source_unique
    ON yichen_server.conversation_actors(workspace_id, native_device_id, native_source_workspace_id)
    WHERE actor_kind = 'ai' AND native_principal_id IS NOT NULL;
CREATE FUNCTION yichen_server.validate_conversation_actor_scope() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE scope_type text;
BEGIN
    SELECT scope_kind INTO STRICT scope_type FROM yichen_server.conversation_scopes
    WHERE workspace_id = NEW.workspace_id;
    IF scope_type = 'server' THEN
        IF NEW.actor_kind IS NULL THEN
            NEW.actor_kind := CASE WHEN NEW.member_id IS NULL THEN 'ai' ELSE 'human' END;
        END IF;
        IF (NEW.member_id IS NOT NULL) <> (NEW.actor_kind = 'human') THEN
            RAISE EXCEPTION 'server conversation actor kind mismatch';
        END IF;
    ELSIF NEW.member_id IS NOT NULL OR NEW.native_principal_id IS NULL OR NEW.actor_kind IS NULL THEN
        RAISE EXCEPTION 'personal conversation actor requires native source';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER validate_conversation_actor_scope BEFORE INSERT OR UPDATE ON yichen_server.conversation_actors
FOR EACH ROW EXECUTE FUNCTION yichen_server.validate_conversation_actor_scope();

ALTER TABLE yichen_server.conversation_messages
    ALTER COLUMN author_role_id DROP NOT NULL,
    ALTER COLUMN author_role_label DROP NOT NULL,
    ALTER COLUMN author_role_kind DROP NOT NULL,
    ADD COLUMN author_kind text,
    ADD COLUMN author_native_principal_id text,
    ADD COLUMN author_source_device_id character(32),
    ADD COLUMN author_source_workspace_id text,
    ADD COLUMN author_avatar_data_url text;
UPDATE yichen_server.conversation_messages m SET author_kind = a.actor_kind
FROM yichen_server.conversation_actors a
WHERE a.workspace_id = m.workspace_id AND a.actor_id = m.author_member_id;
ALTER TABLE yichen_server.conversation_messages
    ALTER COLUMN author_kind SET NOT NULL,
    ADD CONSTRAINT conversation_message_author_kind_valid CHECK (author_kind IN ('human', 'ai')),
    ADD CONSTRAINT conversation_message_avatar_size CHECK (
        author_avatar_data_url IS NULL OR octet_length(author_avatar_data_url) <= 43720);
CREATE FUNCTION yichen_server.validate_conversation_message_snapshot() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE scope_type text;
DECLARE actor yichen_server.conversation_actors%ROWTYPE;
BEGIN
    SELECT scope_kind INTO STRICT scope_type FROM yichen_server.conversation_scopes
    WHERE workspace_id = NEW.workspace_id;
    SELECT * INTO STRICT actor FROM yichen_server.conversation_actors
    WHERE workspace_id = NEW.workspace_id AND actor_id = NEW.author_member_id;
    IF NEW.author_kind IS NULL THEN NEW.author_kind := actor.actor_kind; END IF;
    IF NEW.author_kind <> actor.actor_kind THEN RAISE EXCEPTION 'conversation author kind mismatch'; END IF;
    IF scope_type = 'server' THEN
        IF NEW.author_role_id IS NULL OR NEW.author_role_label IS NULL OR NEW.author_role_kind IS NULL THEN
            RAISE EXCEPTION 'server conversation requires original role snapshot';
        END IF;
    ELSE
        IF NEW.author_role_id IS NOT NULL OR NEW.author_role_label IS NOT NULL OR NEW.author_role_kind IS NOT NULL
            OR NEW.author_native_principal_id IS DISTINCT FROM actor.native_principal_id
            OR NEW.author_source_device_id IS DISTINCT FROM actor.native_device_id
            OR NEW.author_source_workspace_id IS DISTINCT FROM actor.native_source_workspace_id THEN
            RAISE EXCEPTION 'personal conversation author snapshot mismatch';
        END IF;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER validate_conversation_message_snapshot BEFORE INSERT OR UPDATE ON yichen_server.conversation_messages
FOR EACH ROW EXECUTE FUNCTION yichen_server.validate_conversation_message_snapshot();

CREATE TABLE yichen_server.conversation_native_profiles (
    workspace_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    profile_revision text NOT NULL CHECK (char_length(profile_revision) BETWEEN 1 AND 256),
    profile_fingerprint character(64) NOT NULL CHECK (profile_fingerprint ~ '^[a-f0-9]{64}$'),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    avatar_data_url text CHECK (avatar_data_url IS NULL OR octet_length(avatar_data_url) <= 43720),
    accepting boolean NOT NULL DEFAULT false,
    inbound_workspace_event_sequence bigint NOT NULL DEFAULT 0 CHECK (inbound_workspace_event_sequence >= 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE
);
CREATE TABLE yichen_server.conversation_native_profile_revisions (
    workspace_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    profile_revision text NOT NULL CHECK (char_length(profile_revision) BETWEEN 1 AND 256),
    profile_fingerprint character(64) NOT NULL CHECK (profile_fingerprint ~ '^[a-f0-9]{64}$'),
    PRIMARY KEY (workspace_id, actor_id, profile_revision),
    FOREIGN KEY (workspace_id, actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE
);
CREATE TABLE yichen_server.conversation_mutation_receipts (
    workspace_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    native_source_workspace_id text NOT NULL,
    native_principal_id character(64) NOT NULL,
    mutation_id text NOT NULL CHECK (char_length(mutation_id) BETWEEN 1 AND 256),
    request_fingerprint character(64) NOT NULL CHECK (request_fingerprint ~ '^[a-f0-9]{64}$'),
    message_id character(32) NOT NULL,
    PRIMARY KEY (workspace_id, actor_id, native_source_workspace_id, native_principal_id, mutation_id),
    FOREIGN KEY (workspace_id, actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, message_id)
        REFERENCES yichen_server.conversation_messages(workspace_id, message_id) ON DELETE CASCADE
);

-- Retain the original relay ledger, now usable by native actors as well as
-- Server guests. Exact ACK facts must survive batches and short sessions.
ALTER TABLE yichen_server.conversation_guest_ai_deliveries
    DROP CONSTRAINT conversation_guest_ai_deliveries_workspace_id_actor_id_fkey,
    ADD FOREIGN KEY (workspace_id, actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE,
    ADD COLUMN event_id text,
    ADD COLUMN acknowledged_at_unix_ms bigint CHECK (acknowledged_at_unix_ms > 0);
ALTER TABLE yichen_server.conversation_guest_ai_deliveries
    ADD FOREIGN KEY (workspace_id, message_id)
        REFERENCES yichen_server.conversation_messages(workspace_id, message_id);
UPDATE yichen_server.conversation_guest_ai_deliveries SET event_id = message_id;
ALTER TABLE yichen_server.conversation_guest_ai_deliveries ALTER COLUMN event_id SET NOT NULL;
CREATE UNIQUE INDEX conversation_guest_ai_exact_event_unique
    ON yichen_server.conversation_guest_ai_deliveries(workspace_id, actor_id, event_id);
ALTER TABLE yichen_server.conversation_guest_ai_deliveries ALTER COLUMN event_id SET DEFAULT '';
CREATE FUNCTION yichen_server.assign_conversation_delivery_event() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.event_id = '' THEN NEW.event_id := NEW.message_id; END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER assign_conversation_delivery_event BEFORE INSERT ON yichen_server.conversation_guest_ai_deliveries
FOR EACH ROW EXECUTE FUNCTION yichen_server.assign_conversation_delivery_event();
DO $$
DECLARE constraint_name text;
BEGIN
    SELECT conname INTO STRICT constraint_name FROM pg_constraint
    WHERE conrelid = 'yichen_server.conversation_guest_ai_accepted_threads'::regclass
      AND confrelid = 'yichen_server.conversation_guest_ai'::regclass AND contype = 'f';
    EXECUTE format('ALTER TABLE yichen_server.conversation_guest_ai_accepted_threads DROP CONSTRAINT %I',constraint_name);
END;
$$;
ALTER TABLE yichen_server.conversation_guest_ai_accepted_threads
    ADD FOREIGN KEY (workspace_id, actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE;
ALTER TABLE yichen_server.conversation_guest_ai_reply_receipts
    DROP CONSTRAINT conversation_guest_ai_reply_receipts_workspace_id_actor_id_fkey,
    ADD FOREIGN KEY (workspace_id, actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE,
    ADD COLUMN request_fingerprint character(64),
    ADD COLUMN publication_receipt_json text;
ALTER TABLE yichen_server.conversation_guest_ai_reply_receipts
    ADD FOREIGN KEY (workspace_id, message_id)
        REFERENCES yichen_server.conversation_messages(workspace_id, message_id);
ALTER TABLE yichen_server.framework_reply_receipts
    ADD FOREIGN KEY (workspace_id, message_id)
        REFERENCES yichen_server.conversation_messages(workspace_id, message_id);
ALTER TABLE yichen_server.conversation_guest_ai_status
    DROP CONSTRAINT conversation_guest_ai_status_workspace_id_actor_id_fkey,
    ADD FOREIGN KEY (workspace_id, actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE;
