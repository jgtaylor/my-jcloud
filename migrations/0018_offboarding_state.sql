-- 0018_offboarding_state.sql: D23 offboarding lifecycle state machine.
--
-- The lifecycle gains `offboarding` (suspended, pre-archive) and `purged`
-- (archives deleted) states alongside `archived`. Legacy `offboarded` rows
-- predate the split; map them to `offboarding` — the same suspend
-- semantics, with the archive history they already have.
UPDATE users SET status = 'offboarding' WHERE status = 'offboarded';

-- The retention sweep (and the purge step) look archives up by owner.
CREATE INDEX IF NOT EXISTS idx_user_archives_user_id
    ON user_archives(user_id);