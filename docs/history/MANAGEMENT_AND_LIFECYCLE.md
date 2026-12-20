# Management Suite & User Lifecycle Workflows

> **Status:** FROZEN design intent — the implemented surface is
> `docs/reference/API_SPEC.md` §5; un-built items are tracked in
> `docs/planning/FEATURE_TRIAGE.md`.

The web management suite (`/admin`) provides full administrative control over users, storage quotas, and lifecycle transitions.

## 1. User Onboarding
- **Trigger:** Admin creates a user in `/admin/users/new` OR auto-onboarding occurs on first valid Authelia header login (if `auth.auto_create_users = true`).
- **Automated Steps:**
  1. Create `users` record with default or specified `quota_bytes`.
  2. Provision `/data/users/<username>/files` and `/uploads`.
  3. Seed default welcome folder/README file (optional).
  4. Write `ONBOARD` entry to `lifecycle_audit_log`.

## 2. User Upgrading (Quotas & On-Disk Data)
- **Quota Upgrades:**
  - Instant adjustment via Admin UI (`quota_bytes` update in SQLite).
  - Real-time recalculation option (`POST /admin/users/{id}/recalculate-usage`) that walks the user's disk directory to verify `used_bytes` and repair any drifted `files_metadata` rows.
- **On-Disk Data Upgrades / Bulk Import:**
  - Admins can drop files directly into `/data/users/<username>/files` on the host volume or import from a staging folder via the Admin UI ("Ingest & Re-index").
  - Running the re-indexer generates fresh `file_id`s and `etag`s so connected Nextcloud clients immediately download the newly added files.

## 3. User Off-Boarding (Retention & Archiving)
Off-boarding follows a safe, multi-stage state machine (`active` -> `offboarding` -> `archived` -> `purged`):
- **Step 1: Suspend Access (`status = 'offboarding'`):**
  - Immediately revokes all `app_passwords` (disconnecting Nextcloud desktop/mobile clients) and disables `ssh_keys` (blocking rsync).
  - WebDAV returns `403 Forbidden`.
- **Step 2: Data Retention & Archive:**
  - Admin selects retention policy: **Keep in place (Read-Only)** or **Compress & Archive**.
  - **Compress & Archive:** Background Tokio task streams `/data/users/<username>/files` into `/data/archives/<username>_<YYYYMMDD>.tar.zst` with a SHA-256 checksum manifest and records an entry in `user_archives`.
  - Once verified, the live `/data/users/<username>/files` directory is wiped to reclaim active storage, and status becomes `archived`.
- **Step 3: Final Purge:**
  - After retention period expires (or manual admin confirmation), the `.tar.zst` archive and SQLite records are permanently deleted (`PURGE` audit log).

