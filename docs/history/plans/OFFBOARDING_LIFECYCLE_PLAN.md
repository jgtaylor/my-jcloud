# D23 Offboarding Lifecycle — Implementation Plan

> **For Hermes:** execute task-by-task; the committed copy is authoritative.

**Status:** DONE (`82ee831`, 2026-12-29) — archived to `history/plans/`; docs synced in the same pass
**Authoritative-for:** D23 in `docs/planning/FEATURE_TRIAGE.md` ("Complete the offboarding lifecycle")
**Created from:** `f605637` (2026-12-29)
**Spec:** `docs/history/MANAGEMENT_AND_LIFECYCLE.md` §3 (frozen design intent)

**Goal:** Replace the one-shot `offboarded` status with the spec's
`active → offboarding → archived → purged` state machine: suspend step revokes
app passwords, archive step verifies + wipes + records `retain_until`, purge step
deletes archive artifacts, and every transition lands an audit row.

---

## Current state (verified in code, 2026-12-29)

- `POST /admin/offboard` (`src/web/admin/users.rs:111`): archives
  (`archive_user`, tar+zstd, SHA-256 computed while writing) then one-shot
  `UPDATE users SET status='offboarded'`. No audit row, no app-password
  revocation, no wipe, no `retain_until`, no manifest.
- `archive_user` (~`src/web/admin/users.rs:228`): streams to
  `<data>/archives/<username>-<stamp>.tar.zstd`, returns `(path, sha256_hex)`.
  Archive root = `storage::user_root` = `<data>/users/<username>/files`.
- `user_archives` table (`migrations/0001_init.sql`): `retain_until TEXT` column
  exists but is never written. `RetentionConfig.default_archive_days`
  (`src/config/mod.rs:166`, default 90) is never read.
- Status gates already exist: `UserRow::is_active()` (`src/auth/users.rs:47`);
  app-password auth → 403 for non-active (`src/auth/app_passwords.rs:215`);
  proxy-header path → 403 (`src/auth/users.rs:284`); session path → None for
  non-active (`src/auth/sessions.rs:283`); rsync auth rejects non-active
  (`src/ssh_rsync/mod.rs:343`). So suspend-blocking is already in place; the
  gap is the state machine + artifacts + audit.
- Audit helpers: `audit_password_set` / `audit_user_edit`
  (`src/auth/users.rs`); actions are uppercase (`ONBOARD`, `SET_PASSWORD`,
  `USER_EDIT`). `require_admin` returns the acting `UserRow`
  (`src/web/admin/mod.rs:86`) — available as audit actor.
- Routes registered in `src/main.rs:525` (`/admin/offboard`, `/admin/onboard`,
  `/admin/reindex`, …). Admin UI: `templates/admin.html` (status badge renders
  `row.status` generically; Offboard/Re-enable buttons at :244-254).
- Existing tests to update: `admin_flow` (`tests/web_ui.rs:2459`) expects
  offboard → `'offboarded'` + archive stored; "offboarded status retention"
  test (~:2836).

## Design decisions (binding)

1. **States:** `active → offboarding → archived → purged`. Migration 0018 maps
   legacy `offboarded` rows to `offboarding` (same suspend semantics).
2. **Offboard step (revised `POST /admin/offboard`):** `active → offboarding`;
   `DELETE FROM app_passwords WHERE user_id=?` (spec: revoke — disconnects
   desktop/mobile clients); `OFFBOARD` audit row. Archiving moves to its own
   step (spec step 2 is a separate admin choice).
3. **Archive step (new `POST /admin/archive`):** requires `offboarding`.
   `archive_user` → **read-back verification** (re-hash the finished archive,
   compare; mismatch ⇒ delete the bad archive + fail, status unchanged) →
   write manifest sidecar `<archive>.sha256` (sha256sum format
   `<hex>  <basename>\n`) → wipe the files tree (remove children of
   `user_root`; keep the dir) + delete the user's `files_metadata` rows
   (FK cascade covers `public_shares`, `internal_shares`, `wopi_locks`,
   `dav_locks`; explicitly clear `trashbin`/`favorites`/`versions`/album
   membership rows that lack a `file_id` cascade — verify per table) →
   `INSERT user_archives` with `retain_until = now + default_archive_days`
   days → `status='archived'` → `ARCHIVE` audit row (details: path, sha256,
   size_bytes).
4. **Purge step (new `POST /admin/purge`):** requires `archived`. Delete the
   archive file + manifest sidecar, `DELETE FROM user_archives WHERE user_id=?`
   (all rows for the cycle), `status='purged'`, `PURGE` audit row. `purged` is
   terminal: no re-enable button, endpoint rejects it.
5. **Lazy auto-purge:** archived users whose `retain_until` has passed are
   purged on admin-page render (`load_and_render`) — trashbin lazy-purge
   precedent. This is what makes `retain_until` + `default_archive_days` live.
   Errors are logged (`tracing::warn!`), never fail the render.
6. **Reindex audit:** `POST /admin/reindex` writes one `REINDEX` audit row
   (details: `{"users": N}`) after the loop.
7. **Onboard (revised):** `offboarding`/`archived` → `active`
   (`offboarded_at = NULL`). `purged` rejected. App passwords stay revoked
   (documented); ssh keys untouched — rsync is blocked by the status gate
   (`ssh_rsync/mod.rs:343`), no schema change.
8. **Audit helper:** add generic
   `audit_lifecycle(pool, actor: &UserRow, target_username: &str, action: &str, details: serde_json::Value)`
   in `src/auth/users.rs`, modeled on `audit_user_edit`. New actions:
   `OFFBOARD`, `ARCHIVE`, `PURGE`, `REINDEX` (uppercase, matching existing).

## Tasks

### Task 1 — Plan file + commit (done when this file is committed)

Commit `docs(planning): D23 offboarding lifecycle plan` with this file.

### Task 2 — Migration 0018

- Create `migrations/0018_offboarding_state.sql`:
  `UPDATE users SET status = 'offboarding' WHERE status = 'offboarded';`
  plus `CREATE INDEX IF NOT EXISTS idx_user_archives_user_id ON user_archives(user_id);`
  (skip the index if 0001 already has an equivalent).
- `touch src/lib.rs` (sqlx `migrate!` convention).
- Verify: `cargo check` builds; existing `admin_flow` still passes its
  offboard assertions only after Task 4 rewrites them (expect interim failure
  on the status string — fix in Task 5, not here).

### Task 3 — Audit helper + offboard step revision

- `src/auth/users.rs`: add `audit_lifecycle` (INSERT into
  `lifecycle_audit_log` — copy the column list from `audit_user_edit`).
- `src/web/admin/users.rs` offboard handler: require the user is `active`
  (else 409-style message via the existing error-render path); set
  `status='offboarding'`, `offboarded_at=now`; `DELETE FROM app_passwords
  WHERE user_id=?`; `audit_lifecycle(actor, target, "OFFBOARD", {})`.
  Drop the archive call from this step.

### Task 4 — Archive + purge handlers + routes

- `src/web/admin/users.rs`:
  - `archive` handler: status gate `offboarding`; call `archive_user`;
    read-back verify; write `<archive>.sha256`; wipe tree children +
    `DELETE FROM files_metadata WHERE user_id=?` (+ non-cascading child tables
    per decision 3); INSERT `user_archives` (id uuid, user_id, username,
    archive_path, sha256_checksum, size_bytes, created_at, retain_until);
    `status='archived'`; `ARCHIVE` audit.
  - `purge` handler: status gate `archived`; delete archive file + sidecar
    (ignore missing); `DELETE FROM user_archives WHERE user_id=?`;
    `status='purged'`; `PURGE` audit.
  - Shared helper `purge_archived_row(pool, config, user_row) -> Result<()>`
    used by both `purge` and the lazy sweep (decision 5).
  - `load_and_render`: run the lazy sweep first (purge `archived` users with
    `retain_until < now`), warn-log failures.
  - `onboard`: accept `offboarding`/`archived` only; reject `purged`.
  - `reindex`: `audit_lifecycle(actor, "*", "REINDEX", {"users": count})`
    after the loop (actor = the admin from `require_admin`).
- `src/main.rs`: register `POST /admin/archive`, `POST /admin/purge` next to
  the existing admin routes (~:525).

### Task 5 — Admin UI

- `templates/admin.html`: per-status buttons —
  `active`: Offboard (existing); `offboarding`: **Archive** (`/admin/archive`)
  + Re-enable; `archived`: **Purge** (`/admin/purge`) + Re-enable; `purged`:
  no action buttons. Status badge already renders `row.status` generically —
  verify `archived`/`purged`/`offboarding` read fine (they do: plain text).

### Task 6 — Tests (`tests/web_ui.rs`)

- Rewrite `admin_flow` offboard section: offboard → `offboarding` + app
  passwords gone + `OFFBOARD` audit row; then archive → `archived` + archive
  file + `.sha256` sidecar exists + `retain_until` set + files tree empty +
  `files_metadata` rows gone + `ARCHIVE` audit; purge → archive file gone +
  `user_archives` rows gone + `purged` + `PURGE` audit; onboard from
  `archived` → `active`.
- New tests: lazy auto-purge (backdate `retain_until`, GET `/admin`, assert
  purged + audit); status-gate rejects (archive a non-offboarding user, purge
  a non-archived one, onboard a `purged` user); `REINDEX` audit row; DAV 403
  for an `offboarding` user via proxy headers (add only if not already
  covered).
- Update the "offboarded status retention" test (~:2836) to the new status
  strings.

### Task 7 — Gate

`cargo test --workspace` (baseline 296/0/1 + new tests), `cargo clippy
--workspace --all-targets` 0 warnings, `cargo fmt --check`,
`scripts/check-docs.sh`.

### Task 8 — Docs sync + commit split

- Commit 2 (feat): migration + src + templates + tests. Message cites the
  state machine, the audit actions, and the gate numbers.
- Commit 3 (docs):
  - `docs/reference/DATABASE_SCHEMA.md` §5.1/§5.2 rewrite for the new state
    machine + `retain_until` written at archive time; `Last verified` stamp.
  - `docs/reference/API_SPEC.md` §5 admin table: add `/admin/archive`,
    `/admin/purge`; update the offboard description; stamp.
  - `docs/reference/CONFIG_AND_PODMAN.md`: note `default_archive_days` now
    drives `retain_until` + lazy purge (line ~65 area); stamp.
  - `docs/planning/FEATURE_TRIAGE.md`: D23 → DONE (`<hash>`), keep any
    UNVERIFIED notes.
  - `docs/STATUS.md` + `docs/history/PROJECT_STATUS.md` entries.
  - Move this plan to `docs/history/plans/` with a completion header.
  - `scripts/check-docs.sh` clean; STATUS.md ≤ 100 lines.

## Risks / notes

- **Legacy `offboarded` rows** keep their old archives; mapping them to
  `offboarding` lets an admin archive (creating a second archive) or leave them
  — acceptable, append-only archive history.
- **Wipe is destructive by design** (spec): read-back verification is the only
  gate before children of the files tree are removed.
- **No background sweeper**: auto-purge rides admin-page renders (trashbin
  precedent). A cron/systemd sweep is future work if idle servers need it.
- `MANAGEMENT_AND_LIFECYCLE.md` is a frozen history spec — do not rewrite it;
  the reference docs carry the implemented truth.