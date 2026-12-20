-- 0004_optimizations.sql: performance indexes + the app-password lookup digest.
-- See docs/OPTIMIZATION_CANDIDATES.md.

-- Login Flow v2 pruning scanned login_flow_sessions on every
-- POST /index.php/login/v2 because expires_at was unindexed.
CREATE INDEX IF NOT EXISTS idx_login_flow_expires ON login_flow_sessions(expires_at);

-- App-password lookup digest: Basic-auth verification argon2-checks exactly
-- one row (WHERE lookup_hash = ?) instead of scanning every device hash for
-- the user. lookup_hash = HMAC-SHA256(session secret, plaintext), hex — never
-- the plaintext and never the Argon2 hash itself. Rows created before this
-- migration keep NULL and fall back to the linear scan
-- (see src/auth/app_passwords.rs::verify_basic_auth).
ALTER TABLE app_passwords ADD COLUMN lookup_hash TEXT;
CREATE INDEX IF NOT EXISTS idx_app_passwords_lookup ON app_passwords(user_id, lookup_hash);

-- public_shares(file_id): share counts are looked up by file_id.
CREATE INDEX IF NOT EXISTS idx_public_shares_file_id ON public_shares(file_id);