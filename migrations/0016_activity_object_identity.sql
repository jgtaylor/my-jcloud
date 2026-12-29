-- D20: the activity feed reads file-lifecycle events from
-- lifecycle_audit_log — the table migration 0001 created for the user
-- lifecycle audit. The object identity becomes indexed columns so the
-- per-file history filter is a plain indexed lookup; the user-lifecycle
-- rows (ONBOARD/SET_PASSWORD/USER_EDIT) leave these NULL and stay out of
-- the feed (they carry no i64 object identity).

ALTER TABLE lifecycle_audit_log ADD COLUMN object_type TEXT;
ALTER TABLE lifecycle_audit_log ADD COLUMN object_id INTEGER;
ALTER TABLE lifecycle_audit_log ADD COLUMN object_name TEXT;

CREATE INDEX idx_audit_actor ON lifecycle_audit_log(actor_username);
CREATE INDEX idx_audit_object ON lifecycle_audit_log(object_id);
