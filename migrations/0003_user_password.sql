-- 0003_user_password.sql: local login password for the Authelia-less fallback
-- auth channel (Nextcloud-style: Argon2id hash stored on the users row).
-- Nullable: users without a hash cannot log in with a password locally and
-- rely on reverse-proxy headers / app-password Basic auth instead.

ALTER TABLE users ADD COLUMN password_hash TEXT;
ALTER TABLE users ADD COLUMN password_updated_at TEXT;

-- session_revocations: per-user "log out everywhere" watermark. Any session
-- token issued at or before the recorded epoch is rejected, so logout (and
-- password resets) take effect immediately despite the stateless cookie.
CREATE TABLE session_revocations (
    user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    revoked_epoch INTEGER NOT NULL
);
