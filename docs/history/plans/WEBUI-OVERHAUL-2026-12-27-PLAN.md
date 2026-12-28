# Web UI Overhaul, Collabora/WOPI, Groups & Sharing, Help Center & Admin Analytics — Parallel Implementation Plan

> **ARCHIVED 2026-12-28 — workstream complete.** Phase 0 + A1–A10 (`874e460`…`2598bac`, merged `5ccce22`); B1–B6 (`ae5265a`…`980c096`, merged `13a513d`); Phase 2.2 wiring `54fee9f`; reference-docs sync `ecfc89b`; final gate 264 passed / 0 failed / 1 ignored, clippy + fmt clean.

> **For Hermes / Autonomous Agents:** Execute Phase 0 serially on `main`, then dispatch **Agent A** (`work/web-files-overhaul`) and **Agent B** (`work/admin-analytics-and-stubs`) in parallel worktrees with exclusive file ownership, and finish with Phase 2 serial integration & verification on `main`.

**Goal:** Overhaul the `my-jcloud` Web UI into a full-viewport, drag-and-drop file explorer with an in-page pop-out gallery/preview lightbox (no separate preview pages, no video auto-play, MIME context menus, `.gz`/`.tar.gz` compression, inline image editing via `image`, PDF + OOXML snippet previews, full Collabora Online / WOPI integration with greyed-out "Edit File" fallback when offline/unconfigured, Groups + Internal/External Sharing, a comprehensive Help Center, and configurable branding), and upgrade the Admin console with a dual-source Traffic/Attack/Login Log Analysis dashboard, Group Management, Collabora/App Configs, and User Notifications — while keeping 100% compatibility with Nextcloud desktop/iOS sync clients.

**Architecture:** Retain the single-binary, zero-bundler stack (**Actix-Web 4.23 + SQLx 0.9 SQLite + Askama 0.16 + HTMX 2.0 + Alpine.js 3.17 + Tailwind CSS v4 CDN**). Refactor monolithic `templates/files.html` (71 KB) and `src/web/admin.rs` (941 lines) into modular Askama partials and Rust submodules. All file mutations (move, compress, image edit, WOPI `PutFile`) go through `webdav::storage` (atomic temp-file swap, quota reserve/settle, `files_metadata` sync, ETag propagation, share/album snapshot-restore) so WebDAV and iOS/desktop clients stay strictly consistent.

**Tech Stack:** Rust 1.99+ (Edition 2024), `actix-web 4.23`, `sqlx 0.9.1` (runtime queries), `askama 0.16.1`, `image 0.25`, `jcloud-media` (HEIC decode), `tar 0.4`, `flate2 1`, `zip 2` (deflate-only, pure Rust), `quick-xml 0.43`, `reqwest 0.12` (`rustls-tls`, for Collabora WOPI discovery), `hmac` + `sha2` (already in `Cargo.toml`, for WOPI tokens), HTMX 2.0.4, Alpine.js 3.17.6, Tailwind v4.

---

## Current Context & Locked Decisions

- **Base assumption:** Starts after **Hardening Batch 2 (`0.1.0-25`)** is merged to `main` (migrations `0009` & `0010` present, `POST /logout`, login rate limiting, `[server] max_body_size` in place). New migration is **`0011_webui_overhaul.sql`** (created in Phase 0 so both parallel worktrees share one canonical schema with zero numbering conflict).
- **Log analysis source:** **Both** — non-blocking in-app SQLite ring-buffer middleware for live traffic & auth events **plus** an optional external reverse-proxy/app log file reader (`caddy_json`, `apache_combined`, `jcloud_json`) configured in `config.toml`.
- **Image editor save behavior:** **Overwrite in place by default**, with an optional **"Save as copy"** toggle (`<stem>-edited.<ext>`).
- **PDF & Office preview + Collabora/WOPI:**
  - Native browser `<iframe>` for PDFs, inline text/code/Markdown preview, pure-Rust read-only text snippet preview for `.docx`/`.xlsx`/`.pptx`/ODF.
  - **Full Collabora Online / WOPI protocol implementation** (`CheckFileInfo`, `GetFile`, `PutFile`, `Lock`/`Unlock`/`RefreshLock`, HMAC-signed access tokens, discovery XML caching + live online health check, iframe host page).
  - **"Edit File"** in the right-click context menu (and lightbox) is **greyed out / disabled with an explanatory tooltip** whenever Collabora is not configured or is unreachable/offline, and activates automatically once Collabora is configured and online.
- **Groups & Sharing:** Full **Groups** management in Admin + **Internal Sharing** (share files/folders with users or groups, `read` or `write` permission, "Shared with Me" view) alongside upgraded **External Sharing** (password-protected / expiring `/s/{token}` links).
- **Help Center:** Dedicated `/help` section documenting every feature, exact UI steps (e.g. right-click → Compress), keyboard shortcuts, Collabora/WOPI setup instructions, Groups/Sharing, sync clients, and Admin log analysis.
- **Branding:** Configurable `[branding]` section in `config.toml` (`app_name`, `github_url`, `tagline`) + `server.external_url` rendered in the full-viewport shell.
- **Standing Repo Rules (`AGENTS.md`):**
  - Single-binary delivery: templates embedded by Askama, migrations by `sqlx::migrate!`.
  - `#![warn(missing_docs)]` is active in `src/lib.rs` — every new `pub` item must have a doc comment.
  - Never `.unwrap()` in request handlers.
  - Verification gate after every commit:
    ```bash
    cargo test --workspace
    cargo clippy --workspace --all-targets -- -D warnings
    cargo fmt --check
    ```
  - Always commit with explicit pathspecs (`git add <files> && git commit -m "..."`), never `git add -A`.

---

## Parallel Ownership Map (Zero-Conflict Split)

| Phase / Agent | Branch / Worktree | Exclusive File Ownership | Forbidden Files |
| :--- | :--- | :--- | :--- |
| **Phase 0 (Serial)** | `main` (1 foundation commit) | `Cargo.toml`, `migrations/0011_webui_overhaul.sql`, `src/config/mod.rs`, `src/web/mod.rs` (+ existing `PageContext::from_user` callers) | Everything else |
| **Agent A ("files-wopi-help")** | `work/web-files-overhaul` (`../jcloud-files-ui`) | `src/web/files.rs`, `src/web/files/**`, `src/wopi/**`, `src/web/help.rs`, `templates/base.html`, `templates/files.html`, `templates/file_wopi.html`, `templates/shared_with_me.html`, `templates/help.html`, `templates/partials/**` (except `_admin_*.html`), `tests/web_files_overhaul.rs` | `src/web/admin*`, `src/telemetry/**`, `migrations/**`, `src/main.rs`, `src/lib.rs`, `tests/web_ui.rs`, `tests/admin_analytics.rs` |
| **Agent B ("admin-logs-groups")** | `work/admin-analytics-and-stubs` (`../jcloud-admin-logs`) | `src/telemetry/**`, `src/web/admin.rs` → `src/web/admin/**`, `templates/admin*.html`, `templates/partials/_admin_*.html`, `tests/admin_analytics.rs` | `src/web/files*`, `src/wopi/**`, `src/web/help.rs`, `templates/base.html`, `templates/files.html`, `templates/help.html`, `src/main.rs`, `src/lib.rs`, `tests/web_ui.rs`, `tests/web_files_overhaul.rs` |
| **Phase 2 (Serial)** | `main` (merge + wiring) | `src/lib.rs`, `src/main.rs`, `src/web/login.rs`, `src/auth/app_passwords.rs`, `src/web/share.rs`, `tests/web_ui.rs`, `docs/reference/*`, `docs/STATUS.md` | — |

> **Note:** Neither Agent A nor Agent B edits `src/main.rs`, `src/lib.rs`, `migrations/`, or `tests/web_ui.rs`. Each agent writes its own standalone integration test file (`tests/web_files_overhaul.rs` and `tests/admin_analytics.rs`) so both branches compile and pass `cargo test --workspace` independently before Phase 2 wires them into `src/main.rs`.

---

## Phase 0 — Serial Foundation Commit (on `main`, ~10 min)

### Task 0.1: Dependencies, Config Structs, `PageContext` Branding & Canonical Migration `0011_webui_overhaul.sql`

**Files:**
- Modify: `Cargo.toml`
- Create: `migrations/0011_webui_overhaul.sql`
- Modify: `src/config/mod.rs`
- Modify: `src/web/mod.rs` (and update `PageContext::from_user` callers)

**Step 1 (Dependencies in `Cargo.toml`):**
Add under `[dependencies]` right next to `tar = "0.4"`:
```toml
flate2 = "1"
zip = { version = "2", default-features = false, features = ["deflate"] }
reqwest = { version = "0.12", default-features = false, features = ["rustls-tls"] }
```

**Step 2 (Canonical Migration `migrations/0011_webui_overhaul.sql`):**
Putting all new tables into one Phase 0 migration guarantees Agent A (`wopi_locks`, `internal_shares`, `groups`, `group_members`) and Agent B (`http_access_log`, `auth_events`, `admin_kv`, `user_notifications`, `groups`, `group_members`) share identical SQLite DDL with zero migration-version collisions:
```sql
-- ============================================================================
-- 0011_webui_overhaul.sql
-- Telemetry/audit logs, Admin KV, User Notifications, Groups, Internal Shares,
-- and Collabora/WOPI file locks.
-- ============================================================================

-- 1. In-app HTTP traffic ring buffer for Admin Log Analysis.
CREATE TABLE IF NOT EXISTS http_access_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,                  -- ISO-8601 UTC
    ip TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,                -- Normalized path, query string stripped
    status INTEGER NOT NULL,
    latency_ms INTEGER NOT NULL,
    bytes_sent INTEGER NOT NULL DEFAULT 0,
    user_agent TEXT NOT NULL DEFAULT '',
    username TEXT,                     -- Authenticated user if known
    traffic_class TEXT NOT NULL,       -- webdav_sync | web_ui | ocs_api | public_share | wopi | auth | health | scanner_attack | other
    attack_tag TEXT                    -- NULL or path_traversal | sqli_probe | xss_probe | scanner_probe | auth_bruteforce | bad_bot
);
CREATE INDEX IF NOT EXISTS idx_http_access_ts ON http_access_log(ts);
CREATE INDEX IF NOT EXISTS idx_http_access_class_ts ON http_access_log(traffic_class, ts);
CREATE INDEX IF NOT EXISTS idx_http_access_attack_ts ON http_access_log(attack_tag, ts);
CREATE INDEX IF NOT EXISTS idx_http_access_ip_ts ON http_access_log(ip, ts);

-- 2. Authentication events for Login Analysis & Reporting.
CREATE TABLE IF NOT EXISTS auth_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,                  -- ISO-8601 UTC
    ip TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    channel TEXT NOT NULL,             -- web_login | webdav_basic | login_flow_v2 | proxy_header | share_unlock
    outcome TEXT NOT NULL,             -- success | failure | rate_limited
    detail TEXT NOT NULL DEFAULT '',
    user_agent TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_auth_events_ts ON auth_events(ts);
CREATE INDEX IF NOT EXISTS idx_auth_events_outcome_ts ON auth_events(outcome, ts);
CREATE INDEX IF NOT EXISTS idx_auth_events_ip_ts ON auth_events(ip, ts);
CREATE INDEX IF NOT EXISTS idx_auth_events_user_ts ON auth_events(username, ts);

-- 3. Persisted key-value store for Admin integration & app configs (Collabora/WOPI overrides, UI prefs).
CREATE TABLE IF NOT EXISTS admin_kv (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    updated_by TEXT NOT NULL
);

-- 4. Admin -> User notification queue (Web UI banners + future OCS notifications).
CREATE TABLE IF NOT EXISTS user_notifications (
    id TEXT PRIMARY KEY,                                  -- UUIDv7
    user_id TEXT REFERENCES users(id) ON DELETE CASCADE,  -- NULL = broadcast to all active users
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    level TEXT NOT NULL DEFAULT 'info',                   -- info | warning | alert
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    read_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_user_notifications_user ON user_notifications(user_id, created_at);

-- 5. User Groups (managed in Admin UI; usable as internal share targets).
CREATE TABLE IF NOT EXISTS groups (
    id TEXT PRIMARY KEY,               -- UUIDv7
    name TEXT NOT NULL UNIQUE,         -- Lowercase slug/display name (e.g. 'family', 'engineering')
    description TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS group_members (
    group_id TEXT NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'member', -- member | manager
    added_at TEXT NOT NULL,
    PRIMARY KEY (group_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_group_members_user ON group_members(user_id);

-- 6. Internal Shares (owner shares a file or directory with a specific user OR group).
CREATE TABLE IF NOT EXISTS internal_shares (
    id TEXT PRIMARY KEY,                                       -- UUIDv7
    owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    file_id INTEGER NOT NULL REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    target_type TEXT NOT NULL CHECK (target_type IN ('user', 'group')),
    target_id TEXT NOT NULL,                                   -- users.id or groups.id
    permission TEXT NOT NULL DEFAULT 'read' CHECK (permission IN ('read', 'write')),
    expires_at TEXT,                                           -- Optional ISO-8601 UTC
    created_at TEXT NOT NULL,
    UNIQUE (file_id, target_type, target_id)
);
CREATE INDEX IF NOT EXISTS idx_internal_shares_owner ON internal_shares(owner_user_id);
CREATE INDEX IF NOT EXISTS idx_internal_shares_target ON internal_shares(target_type, target_id);

-- 7. Collabora / WOPI active document locks (per file_id).
CREATE TABLE IF NOT EXISTS wopi_locks (
    file_id INTEGER PRIMARY KEY REFERENCES files_metadata(file_id) ON DELETE CASCADE,
    lock_id TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at TEXT NOT NULL,          -- ISO-8601 UTC (default 30 min TTL, refreshed by REFRESH_LOCK)
    updated_at TEXT NOT NULL
);
```

**Step 3 (Config structs in `src/config/mod.rs`):**
Add three `#[serde(default)]` sections to `AppConfig`:
```rust
/// `[branding]` section — Web UI identity and links.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BrandingConfig {
    /// Display name shown in the sidebar, page titles, and login screen.
    pub app_name: String,
    /// Optional project/source repository URL shown in the Web UI footer.
    pub github_url: String,
    /// Short subtitle shown under the app name in the login/shell chrome.
    pub tagline: String,
}

impl Default for BrandingConfig {
    fn default() -> Self {
        Self {
            app_name: "my-jcloud".to_string(),
            github_url: "https://github.com/jgtaylor/my-jcloud".to_string(),
            tagline: "Lightweight Cloud Storage".to_string(),
        }
    }
}

/// `[admin_logs]` section — in-app traffic/auth ring buffer & optional external proxy log reader.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AdminLogsConfig {
    /// Enable the in-app SQLite request & auth telemetry middleware.
    pub enabled: bool,
    /// Days of telemetry rows to retain before background pruning.
    pub retention_days: u32,
    /// Hard upper bound on rows kept in `http_access_log` (oldest pruned first).
    pub max_rows: u64,
    /// Optional path to an external reverse-proxy or JSON log file (empty = disabled).
    pub external_log_path: String,
    /// Format of `external_log_path`: `"auto"`, `"caddy_json"`, `"apache_combined"`, or `"jcloud_json"`.
    pub external_log_format: String,
}

impl Default for AdminLogsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: 30,
            max_rows: 250_000,
            external_log_path: String::new(),
            external_log_format: "auto".to_string(),
        }
    }
}

/// `[integrations]` section — Collabora Online (WOPI) & notification hooks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegrationsConfig {
    /// Internal/reachable base URL of Collabora Online / CODE (e.g. `https://office.example.com` or `http://127.0.0.1:9980`). Empty = unconfigured.
    pub collabora_url: String,
    /// Optional browser-facing Collabora URL if different from `collabora_url` (defaults to `collabora_url` when empty).
    pub collabora_public_url: String,
    /// Master toggle for Collabora/WOPI editing.
    pub collabora_wopi_enabled: bool,
    /// HMAC-SHA256 signing secret for WOPI access tokens (auto-generated ephemeral key per boot if empty).
    pub collabora_wopi_secret: String,
    /// Allow self-signed TLS certs when fetching `/hosting/discovery` on a LAN Collabora instance.
    pub collabora_allow_insecure_tls: bool,
    /// Discovery XML cache TTL in seconds (default 300s).
    pub collabora_discovery_ttl_secs: u64,
    /// Optional webhook URL for admin user-notification fan-out (stub).
    pub notifications_webhook_url: String,
}

impl Default for IntegrationsConfig {
    fn default() -> Self {
        Self {
            collabora_url: String::new(),
            collabora_public_url: String::new(),
            collabora_wopi_enabled: false,
            collabora_wopi_secret: String::new(),
            collabora_allow_insecure_tls: false,
            collabora_discovery_ttl_secs: 300,
            notifications_webhook_url: String::new(),
        }
    }
}
```
Wire `pub branding: BrandingConfig`, `pub admin_logs: AdminLogsConfig`, and `pub integrations: IntegrationsConfig` onto `AppConfig`.

**Step 4 (`PageContext` in `src/web/mod.rs`):**
Extend `PageContext` with `app_name`, `github_url`, `external_url`, `tagline` and add `PageContext::from_user_with_config(user: &UserRow, active_nav: &str, config: &AppConfig) -> Self` (keeping `from_user` delegating with `AppConfig::default()` for smooth migration).

**Step 5 (Verify & Branch):**
```bash
cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --check
git add Cargo.toml Cargo.lock migrations/0011_webui_overhaul.sql src/config/mod.rs src/web/mod.rs
git commit -m "chore: Phase 0 foundation (deps, migration 0011, branding/logs/collabora config, PageContext)"
git worktree add -b work/web-files-overhaul ../jcloud-files-ui main
git worktree add -b work/admin-analytics-and-stubs ../jcloud-admin-logs main
```

---

## Agent A Track — `work/web-files-overhaul` (Files Tree, Lightbox, Compression, Image Editor, Collabora/WOPI, Sharing & Help)

### Task A1: Backend Cross-Directory Move (`POST /files/move`)

**Files:**
- Modify: `src/web/files/actions.rs`, `src/web/files.rs`
- Create: `tests/web_files_overhaul.rs`

**Behavior & Sync-Client Compatibility:**
- Endpoint: `POST /files/move` accepting JSON or form (`src`: relative path of file/folder, `dest_dir`: target parent relative path, `""` for root).
- Security & invariants:
  1. Resolve `src` via `storage::resolve_within(&root, src)` and `dest_dir` via `resolve_dir(&root, dest_dir)` (must be an existing directory).
  2. Reject moving root (`src.is_empty()`), moving into self/descendant (`dest_dir == src || dest_dir.starts_with(&format!("{src}/"))` → `400`). Moving into current parent returns `200 {"ok":true,"unchanged":true,"rel":src}`.
  3. Compute `dest_abs = dest_dir_abs.join(file_name)`. If `dest_abs.exists()` → `409 Conflict`.
  4. Snapshot public shares (`storage::snapshot_shares`), internal shares (`internal_shares` rows keyed by `file_id`), and album memberships before touching DB.
  5. Rename on disk inside `tokio::task::spawn_blocking`, remove old metadata, sync new entry/subtree (`sync_subtree` / `sync_entry`), restore shares/memberships against new `file_id`s, and propagate ETags on **both** old parent and new parent (`storage::propagate_dir_etags`).
  6. Return JSON `{"ok": true, "from": old_rel, "to": new_rel}`.

**TDD Cycle:**
- Tests in `tests/web_files_overhaul.rs`: `move_file_across_dirs_updates_disk_db_and_preserves_shares`, `move_dir_into_self_or_descendant_400`, `move_collision_409`, `move_traversal_400`.
- Run `cargo test --test web_files_overhaul move_` → red → implement → workspace gate green → commit.

---

### Task A2: Backend Archive Compression (`POST /files/compress` — `.gz` for files, `.tar.gz` for directories)

**Files:**
- Create: `src/web/files/compress.rs`
- Modify: `src/web/files.rs`, `tests/web_files_overhaul.rs`

**Behavior & Invariants:**
- Endpoint: `POST /files/compress` (`path`: relative path of file or directory).
- Target naming: file `a/report.txt` → `a/report.txt.gz`; directory `a/proj` → `a/proj.tar.gz`. Collision → `409 Conflict`.
- `spawn_blocking` streaming write to sibling temp file `.jcloud-compress-<uuid>.tmp`:
  - **File → `.gz`:** `std::io::copy` into `flate2::write::GzEncoder`.
  - **Directory → `.tar.gz`:** `tar::Builder::new(GzEncoder::new(...))` walking recursively with `follow_symlinks(false)` and a visited canonical `(dev, ino)` set to block symlink cycles; archives relative to directory basename.
- Check compressed byte size against user quota (`storage::try_adjust_used_bytes`); if over quota, remove temp file and return `507 Insufficient Storage`.
- Atomic `std::fs::rename` → `storage::sync_entry` (updates `files_metadata` + propagates ancestor ETags).
- Returns `{"ok": true, "archive_rel": archive_rel, "size": size, "size_display": ...}`.

**TDD Cycle:**
- Tests: `compress_file_produces_valid_gz`, `compress_dir_produces_valid_tar_gz`, `compress_respects_quota_507`, `compress_collision_409`.
- Red → implement → workspace gate green → commit.

---

### Task A3: Backend Lightweight Office Preview (`GET /files/office-preview?file=<rel>`)

**Files:**
- Create: `src/web/files/office.rs`
- Modify: `src/web/files.rs`, `tests/web_files_overhaul.rs`

**Behavior & Invariants:**
- Pure-Rust OOXML/ODF text snippet extractor using `zip::ZipArchive` + `quick_xml::Reader` inside `spawn_blocking`.
- Supported extensions: `.docx` (`word/document.xml` `<w:t>`), `.pptx` (`ppt/slides/slide*.xml` `<a:t>`), `.xlsx` (`xl/sharedStrings.xml` + `xl/worksheets/sheet1.xml`, up to 100 rows × 20 cols), `.odt`/`.ods`/`.odp` (`content.xml` `<text:p>`/`<text:h>`).
- Guardrails: max source file `25 MiB`, max XML entry read `2 MiB` (`Read::take`), output snippet capped at `32 KiB` / `400` lines (`truncated: bool`).
- Response JSON includes `name`, `rel`, `kind`, `size_display`, `snippet`, `truncated`, `collabora_configured`, `collabora_online`, `collabora_open_url`.

**TDD Cycle:**
- Tests building minimal in-memory `.docx`, `.pptx`, and `.xlsx` ZIP fixtures and asserting extracted text + Collabora status flags.
- Red → implement → workspace gate green → commit.

---

### Task A4: Backend Image Editor (`POST /files/image-edit` via `image` + `jcloud-media`)

**Files:**
- Create: `src/web/files/image_edit.rs`
- Modify: `src/web/files.rs`, `tests/web_files_overhaul.rs`

**Request Schema (JSON):**
`file`, `rotate` (`0|90|180|270`), `flip_h`, `flip_v`, `crop: Option<{x, y, width, height}>`, `brightness` (`-100..=100`), `contrast` (`-100.0..=100.0`), `grayscale`, `save_mode` (`"overwrite"` default | `"copy"` → `<stem>-edited.<ext>`, appending `-2`, `-3` on collision).

**Processing & Sync Guarantees:**
- Caps: source ≤ `32 MiB`, decoded pixels ≤ `48_000_000` (48 MP).
- Decode via `jcloud_media::decode_image(&src_abs)` (handles JPEG/PNG/WebP/GIF/BMP/TIFF + iPhone HEIC).
- Apply deterministic pipeline in `spawn_blocking`: rotate → flip → bounds-checked crop (`400` if out of bounds) → brightness → contrast → grayscale.
- Encode to temp file `.jcloud-edit-<uuid>.tmp` preserving format (HEIC requires `save_mode == "copy"` outputting `.jpg`; overwriting HEIC returns `400` explaining to enable "Save as copy").
- Quota check on size delta (`new - old` for overwrite, `new` for copy); on `507` delete temp file.
- Atomic rename → `storage::sync_entry` (updates ETag + mtime + size so sync clients pull the edit and thumbnail cache auto-invalidates).

**TDD Cycle:**
- Tests: `image_edit_rotate_90_overwrites_and_updates_etag`, `image_edit_crop_save_as_copy_preserves_original`, `image_edit_crop_oob_400`, `image_edit_quota_507`.
- Red → implement → workspace gate green → commit.

---

### Task A5: Full Collabora Online / WOPI Integration (`src/wopi/**` + `templates/file_wopi.html`)

**Files:**
- Create: `src/wopi/mod.rs` (discovery XML fetcher/cache + live online status)
- Create: `src/wopi/tokens.rs` (HMAC-SHA256 signed WOPI access tokens)
- Create: `src/wopi/handlers.rs` (WOPI protocol endpoints + `/files/wopi/open` + `/files/wopi/status`)
- Create: `templates/file_wopi.html` (full-viewport Collabora iframe host)
- Modify: `tests/web_files_overhaul.rs`

**Architecture & Exact Endpoints:**
1. **Discovery & Live Online Health Check (`src/wopi/mod.rs`):**
   - `WopiState` holds `Arc<RwLock<DiscoveryCache>>` (`checked_at`, `configured: bool`, `online: bool`, `last_error: Option<String>`, `actions: HashMap<String, WopiAction>` where `WopiAction { edit_url: Option<String>, view_url: Option<String> }`).
   - Reads effective config from `admin_kv` (`key = 'collabora_wopi'`) merged over `config.integrations` so Admin UI changes take effect without restarting the server!
   - `refresh_discovery(&self, pool: &SqlitePool)`: if `collabora_wopi_enabled && !collabora_url.is_empty()`, sends `GET {collabora_url}/hosting/discovery` (5s timeout via `reqwest`), parses `<action ext="..." name="edit|view" urlsrc="..."/>` with `quick-xml`, strips WOPI placeholder query templates (`<rs=DC_LANG&>`), rewrites host to `collabora_public_url` if set, and marks `online = true`. On any network/HTTP/XML error, marks `online = false` and stores `last_error` cleanly (never panics or blocks file listing).
   - `status_snapshot()` returns `{configured, online, extensions, last_error}` (cached up to `collabora_discovery_ttl_secs`; forced refresh via `refresh_now()`).
2. **Signed WOPI Access Tokens (`src/wopi/tokens.rs`):**
   - Payload JSON `{ "uid": user_id, "fid": file_id, "rw": can_write, "exp": unix_secs }` base64url-encoded + `.` + `HMAC-SHA256(secret, payload)` base64url-encoded.
   - Constant-time verification + expiry check.
   - Validated from `?access_token=...` query parameter (and `Authorization: Bearer ...` header) on every `/wopi/files/*` request.
3. **WOPI Host Protocol (`src/wopi/handlers.rs`):**
   - `GET /wopi/files/{file_id}` — **`CheckFileInfo`**: resolves `file_id` (supporting both owner files and `internal_shares` where user has read/write!), returns JSON:
     ```json
     {
       "BaseFileName": "Budget.xlsx",
       "OwnerId": "<owner_user_id>",
       "Size": 12345,
       "UserId": "<user_id>",
       "UserFriendlyName": "<display_name>",
       "Version": "<etag>",
       "LastModifiedTime": "<iso8601>",
       "UserCanWrite": true,
       "UserCanNotWriteRelative": true,
       "SupportsLocks": true,
       "SupportsGetLock": true,
       "SupportsUpdate": true
     }
     ```
   - `GET /wopi/files/{file_id}/contents` — **`GetFile`**: streams file bytes from disk with `X-WOPI-ItemVersion: <etag>`.
   - `POST /wopi/files/{file_id}/contents` — **`PutFile`**: requires `can_write`; checks `X-WOPI-Lock` against `wopi_locks` (returns `409 Conflict` with `X-WOPI-Lock: <current>` on mismatch); writes body to sibling temp file, enforces owner's quota (`507` on overflow), atomically renames, runs `storage::sync_entry` + ETag propagation, returns `200` with `X-WOPI-ItemVersion: <new_etag>`.
   - `POST /wopi/files/{file_id}` — **Lock Operations** (`X-WOPI-Override` header):
     - `LOCK` (if unlocked or expired → upsert `wopi_locks` with 30m TTL; if locked by same `lock_id` → refresh; if different → `409` + `X-WOPI-Lock`)
     - `GET_LOCK` → `200` with `X-WOPI-Lock: <id or empty>`
     - `REFRESH_LOCK` → refresh TTL if matching, else `409`
     - `UNLOCK` → delete lock if matching, else `409`
     - `UNLOCK_AND_RELOCK` → check `X-WOPI-OldLock`, replace with `X-WOPI-Lock`, else `409`
   - `GET /files/wopi/open?file=<rel>` (or `?share_id=<internal_share_id>`): checks `WopiState::online`, mints 4h token, renders `templates/file_wopi.html` which auto-submits a hidden `<form method="post" target="wopi_frame">` with `access_token` + `access_token_ttl` to `{urlsrc}WOPISrc={encoded_external_url}/wopi/files/{file_id}`.
   - `GET /files/wopi/status`: authenticated JSON endpoint returning live `{configured, online, extensions, last_error}`.

**TDD Cycle:**
- Tests in `tests/web_files_overhaul.rs`:
  - `wopi_discovery_xml_parser_extracts_docx_xlsx_pptx_actions`
  - `wopi_token_roundtrip_rejects_tampered_and_expired`
  - `wopi_check_file_info_get_put_and_lock_lifecycle_updates_etag` (full round-trip: `CheckFileInfo` → `LOCK` → `PutFile` with matching lock → `409` on wrong lock → `UNLOCK` → verify new bytes & new ETag in `files_metadata`)
  - `wopi_status_reports_offline_when_unconfigured`
- Red → implement → workspace gate green → commit.

---

### Task A6: Enriched `/files/tree` & `/files/meta` JSON + Internal/External Sharing Backend & "Shared with Me"

**Files:**
- Modify: `src/web/files/api.rs`
- Modify: `src/web/files/shares.rs` (add internal user/group share CRUD + `GET /files/share-targets` + `GET /files/shared` + `GET /files/shared/download`)
- Create: `templates/shared_with_me.html`
- Modify: `src/web/files.rs`, `tests/web_files_overhaul.rs`

**Changes:**
1. **Enriched Tree/Meta JSON (`src/web/files/api.rs`):**
   - `TreeEntryJson` gains: `mime`, `preview_kind` (`image|video|audio|pdf|office|text|none`), `editable_image`, `editable_text`, `wopi_supported: bool` (true for `.docx/.xlsx/.pptx/.odt/.ods/.odp/.rtf/.csv`), `wopi_ready: bool` (`wopi_supported && wopi_state.is_online()`).
   - `MetaJson` gains `wopi_supported`, `wopi_ready`, `wopi_reason` (`""` when ready, or `"Collabora Online is not configured"` / `"Collabora Online is currently offline"`), plus active internal & external share counts.
2. **Internal Sharing (`src/web/files/shares.rs`):**
   - `GET /files/share-targets` — returns JSON `{users: [{id, username, display_name}], groups: [{id, name, member_count}]}` (active users excluding self, plus all groups).
   - `GET /files/shares-for?file=<rel>` — returns JSON `{internal: [...], external: [...]}` for the Share modal.
   - `POST /files/share-internal` — creates/updates `internal_shares` row (`file`, `target_type: "user"|"group"`, `target_id`, `permission: "read"|"write"`, optional `expires`). Verifies owner owns `file` and target exists.
   - `POST /files/share-internal/revoke` — deletes `internal_shares` row owned by caller.
   - `GET /files/shared` — renders `templates/shared_with_me.html` showing all files/folders shared directly with the signed-in user OR with any group they belong to (respecting `expires_at`), with owner name, permission badge (`Read` / `Read & Write`), inline lightbox preview, download (`GET /files/shared/download?share_id=<id>&sub=<rel>`), and Collabora "Edit File" (when `permission == 'write'` and Collabora is online, otherwise greyed out).

**TDD Cycle:**
- Tests in `tests/web_files_overhaul.rs`: `internal_share_to_user_and_group_visible_in_shared_with_me`, `internal_share_download_enforces_membership_and_expiry`, `internal_share_revoke_blocks_access`, `tree_json_exposes_wopi_supported_and_greyed_out_when_offline`.
- Red → implement → workspace gate green → commit.

---

### Task A7: Refactor Templates into Partials + Full-Viewport Branded App Shell

**Files:**
- Modify: `templates/base.html`
- Create: `templates/partials/_sidebar.html`, `templates/partials/_topbar.html`, `templates/partials/_branding_footer.html`

**Design & Layout Changes:**
- **Full-viewport workspace:** Outer shell in `templates/base.html` uses `h-dvh overflow-hidden flex` on `lg:` viewports. Optional Askama block `{% block main_class %}` defaults to centered reading layout for Settings/Admin/Help/Trash, while `files.html` overrides it to `flex-1 min-h-0 flex flex-col overflow-hidden p-gutter-md` so **the file tree fills 100% of the browser pane**.
- **Sidebar Navigation:**
  - `Files` (`/files`), `Shared with Me` (`/files/shared`), `Trash` (`/trash`), `Settings` (`/settings`), `Help` (`/help`), and (for admins) `Admin` (`/admin`).
- **Branding Footer (`_branding_footer.html`):**
  - Displays `{{ page.app_name }}`, `{{ page.tagline }}`, clickable/copyable public URL `{{ page.external_url }}`, and GitHub repository link `{{ page.github_url }}` (when non-empty).

**Verification:** `cargo test --workspace` (Askama compile-checks every template) → commit.

---

### Task A8: Full-Pane File Tree UI — Drag-and-Drop Move, Double-Click Chdir, MIME Context Menu (with Greyed-Out "Edit File") & Share Modal

**Files:**
- Rewrite: `templates/files.html`
- Create: `templates/partials/_files_toolbar.html`, `_files_tree.html`, `_files_details.html`, `_files_context_menu.html`, `_files_share_modal.html`, `_files_modals.html`
- Modify: `tests/web_files_overhaul.rs`

**Required Interactions:**
1. **Full-pane fill:** Tree container uses `flex-1 min-h-0 overflow-y-auto` — no `max-h-[62vh]` cap.
2. **Double-click directory (`@dblclick`):** Changes `currentRoot` to `node.rel`, updates interactive breadcrumbs + URL (`history.replaceState` `?dir=...`), renders a top `.. (Parent Directory)` row when inside a subdir. Single-click chevron expands inline; clicking the **item icon/thumbnail** opens the Pop-Out Lightbox!
3. **Drag-and-Drop Move (Internal) + Upload (External):**
   - Rows have `draggable="true"` with custom MIME `application/x-jcloud-rel`.
   - Dropping onto a folder row, `..` row, or breadcrumb calls `POST /files/move` (blocking self/descendant drops); external OS drops run the upload pipeline.
4. **Right-Click Context Menu (`_files_context_menu.html`, clamped to viewport):**
   - **Directory:** Open as Root, New Subfolder, **Compress to `.tar.gz`**, Share (Internal/External), Rename, Move…, Delete.
   - **File:**
     - Preview (opens Pop-Out Lightbox)
     - **Edit File** (Collabora/WOPI):
       - For Office/Collabora-supported files: **always shown**! When `wopi_ready === true`, opens `/files/wopi/open?file=...`. When `wopi_ready === false` (Collabora unconfigured or offline), **visibly greyed out** (`opacity-45 cursor-not-allowed pointer-events-auto`, `aria-disabled="true"`) with tooltip `"Collabora Online is not configured or offline — see Admin → Integrations or /help"`.
       - For plain text/code/Markdown (`editable_text`): opens inline Text Editor.
     - **Edit Image** (for `editable_image`): opens Lightbox directly in Image Editor mode.
     - Download
     - **Compress to `.gz`**
     - Share (Internal Users/Groups & External Link)
     - Rename, Move…, Delete.
   - **No separate preview page links** anywhere in the tree UI.

**Verification:** HTML assertions in `tests/web_files_overhaul.rs` + workspace gate → commit.

---

### Task A9: Pop-Out Lightbox Preview Layer, In-Preview Context Menu & Inline Image Editor

**Files:**
- Create: `templates/partials/_files_lightbox.html`, `templates/partials/_files_image_editor.html`
- Modify: `templates/files.html`, `tests/web_files_overhaul.rs`

**Lightbox Contract:**
- Triggered by clicking an item icon/thumbnail, pressing `Enter`, or choosing Preview.
- Tight, window-fitted overlay (`fixed inset-0 z-50 bg-black/85 backdrop-blur-sm flex flex-col`): compact top bar (filename, `3 / 12` counter, MIME/size pill, Edit Image / Edit in Collabora / Download / Close `×`), floating Left `‹` & Right `›` arrows, `Escape` closes, `ArrowLeft`/`ArrowRight` step through sibling files in the current directory.
- **Per-MIME rendering:**
  - **Image:** `max-w-[90vw] max-h-[82vh] object-contain` + `?v=<mtime>` cache-buster.
  - **Video:** `<video controls preload="metadata">` — **NO `autoplay` attribute**; paused automatically on prev/next/close.
  - **Audio:** Cover art + `<audio controls preload="metadata">` — **NO `autoplay`**.
  - **PDF:** `<iframe :src="/files/download?file=...&inline=1" class="w-[88vw] h-[82vh] bg-white rounded border-0">`.
  - **Text / Code / Markdown:** Scrollable monospace viewer + inline Edit toggle.
  - **Office (`.docx`/`.xlsx`/`.pptx`/ODF):** Fetches `/files/office-preview?file=...` → displays read-only extracted text snippet + Download button + **"Edit in Collabora"** button (active when `wopi_ready`, **greyed out with tooltip** when Collabora is unconfigured/offline).
- **Right-click context menu inside full preview:** MIME-populated (Image: Quick Rotate 90° CW/CCW, Open Image Editor, Download, Compress `.gz`, Share, Delete; Office: Edit File [active or greyed out], Download, Compress `.gz`, Share, Delete; Video/Audio/PDF: Open in New Tab [PDF], Download, Compress `.gz`, Share, Delete).
- **Inline Image Editor (`_files_image_editor.html`):** Rotate 90° CCW/CW/180°, Flip H/V, interactive drag-to-crop rectangle with live pixel dimensions + Reset, Brightness/Contrast sliders, Grayscale toggle, **"Save as copy"** checkbox (default unchecked = overwrite in place), Apply & Save → `POST /files/image-edit` → immediate cache-busted refresh.

**Verification:** Assertions in `tests/web_files_overhaul.rs` (verifying `<video` has no `autoplay`, keyboard bindings, greyed-out Edit File state, image editor controls) + workspace gate → commit.

---

### Task A10: Comprehensive Help Center (`GET /help`)

**Files:**
- Create: `src/web/help.rs`
- Create: `templates/help.html`
- Modify: `tests/web_files_overhaul.rs`

**Content & Structure (`templates/help.html`):**
Clean, anchor-navigable, filterable/searchable documentation page inside the `base.html` shell covering:
1. **Quick Reference & Keyboard Shortcuts** (`Double-click` folder = make parent, `Click icon` = pop-out preview, `Right-click` = MIME menu, `Esc` = close preview, `←`/`→` = prev/next file, `Enter` = preview selected).
2. **File Tree & Drag-and-Drop** (moving files/folders internally onto folders, `..`, or breadcrumbs vs dropping files from your desktop to upload).
3. **Compression & Archiving** (how to reach it: *Right-click any file → Compress to `.gz`*; *Right-click any folder → Compress to `.tar.gz`*).
4. **Pop-Out Preview & Inline Image Editor** (how to preview images, videos without auto-play, audio, PDFs, Office text snippets; how to right-click inside a preview; how to rotate/crop/adjust images and choose Overwrite vs Save as Copy).
5. **Editing Office Documents with Collabora Online (WOPI)** — **Detailed User & Admin Setup Guide:**
   - Explaining why **"Edit File"** appears greyed out until Collabora is configured and reachable.
   - Step-by-step **Podman / Docker Collabora Online (CODE)** deployment command (setting `aliasgroup1` / `extra_params=--o:ssl.enable=false --o:ssl.termination=true` behind reverse proxy).
   - Exact `config.toml` `[integrations]` snippet (`collabora_url`, `collabora_public_url`, `collabora_wopi_enabled = true`, `collabora_wopi_secret`).
   - Example **Caddy** & **Apache2** reverse-proxy rules (including WebSocket upgrade for `/cool/*` and `/lool/*`).
   - How to verify connectivity via **Admin → Integrations → Test Discovery**.
6. **Groups & Sharing (Internal & External)** (sharing with users or groups, Read vs Read & Write permissions, accessing "Shared with Me", creating password-protected and expiring external `/s/{token}` links).
7. **Sync Clients (Desktop, iOS, WebDAV & SSH/Rsync)** (connecting official Nextcloud Desktop & iOS apps using Login Flow v2 / App Passwords, server URL from `{{ page.external_url }}`).
8. **Admin Console & Traffic/Attack Log Analysis** (reading traffic classes, attack tags, login reports, and configuring external proxy log files).

**TDD Cycle:**
- Test `GET /help` returns 200 and includes sections for Compress, Lightbox, Image Editor, Collabora/WOPI setup, Groups & Sharing, and Admin Logs.
- Red → implement → workspace gate green → commit.

---

## Agent B Track — `work/admin-analytics-and-stubs` (Traffic/Attack Log Analysis, Admin Groups, Collabora Admin Panel & Notifications)

### Task B1: Non-Blocking Telemetry Writer & Retention Pruner (`src/telemetry/mod.rs`, `pruner.rs`)

**Files:**
- Create: `src/telemetry/mod.rs`, `src/telemetry/pruner.rs`
- Create: `tests/admin_analytics.rs`

**Behavior:**
- `TelemetryHandle` wraps a bounded `tokio::sync::mpsc::Sender<TelemetryMsg>` (capacity `4096`) using `try_send` so request latency is never impacted even under a scanner flood.
- `spawn_writer(pool, rx)` flushes batches of up to 200 events or every 500ms in a single SQLite transaction into `http_access_log` and `auth_events`.
- `prune_once(pool, retention_days, max_rows)` enforces both age retention and row cap; `spawn_pruner` runs every 15 minutes.

**TDD Cycle:**
- Tests in `tests/admin_analytics.rs`: `telemetry_writer_flushes_access_and_auth_events`, `pruner_enforces_retention_days_and_max_rows`.
- Red → implement → workspace gate green → commit.

---

### Task B2: Deterministic Traffic & Attack Classifier + Bounded External Log Reader

**Files:**
- Create: `src/telemetry/classifier.rs`, `src/telemetry/external_logs.rs`
- Modify: `src/telemetry/mod.rs`, `tests/admin_analytics.rs`

**Classifier (`classifier::classify(method, raw_uri, status, user_agent)`):**
- Attack tags: `path_traversal` (`../`, `%2e%2e`, `/etc/passwd`), `sqli_probe` (`union select`, `' or '1'='1`, `sleep(`, `information_schema`), `xss_probe` (`<script`, `javascript:`, `onerror=`), `scanner_probe` (`/.env`, `/.git`, `/wp-login`, `/wp-admin`, `/phpmyadmin`, `/xmlrpc.php`, `/actuator`, `/cgi-bin`), `bad_bot` (`sqlmap`, `nikto`, `masscan`, `zgrab`, `nuclei`, `wpscan`), `auth_bruteforce` (`401`/`429` on `/login` or `/remote.php/dav`).
- Traffic classes: `scanner_attack`, `webdav_sync`, `ocs_api`, `public_share`, `wopi`, `auth`, `health`, `web_ui`, `other`.

**External Log Reader (`external_logs.rs`):**
- Reads last `2 MiB` (max `5,000` lines) via `SeekFrom::End` in `spawn_blocking` from `config.admin_logs.external_log_path`.
- Supports `caddy_json`, `apache_combined`, `jcloud_json`, and `auto`; classifies every parsed record through `classifier::classify`. Degrades gracefully with an inline message if path is empty or unreadable.

**TDD Cycle:**
- Unit & integration tests covering every attack tag, traffic class, Caddy JSON, Apache Combined, and missing/unreadable log files.
- Red → implement → workspace gate green → commit.

---

### Task B3: Non-Blocking Actix Telemetry Middleware (`src/telemetry/middleware.rs`)

**Files:**
- Create: `src/telemetry/middleware.rs`
- Modify: `src/telemetry/mod.rs`, `tests/admin_analytics.rs`

**Behavior:**
- Captures client IP (`X-Forwarded-For` leftmost entry ONLY when `config.auth.proxy_mode == true`; else `peer_addr()`), method, normalized path (query string stripped before DB storage; full URI classified in-memory so secrets/tokens are never stored), status, latency_ms, UA (max 256 chars), and enqueues via `try_send`.

**TDD Cycle:**
- Integration test sending legitimate `/files`, `/.env` scanner probe, and traversal probe → asserts `http_access_log` rows and `attack_tag` values.
- Red → implement → workspace gate green → commit.

---

### Task B4: Refactor `src/web/admin.rs` → `src/web/admin/` + Log Analysis & Login Reporting Dashboard

**Files:**
- Refactor: `src/web/admin.rs` → `src/web/admin/mod.rs` + `src/web/admin/users.rs` (preserve all existing routes/behavior)
- Create: `src/web/admin/logs.rs`
- Create: `templates/partials/_admin_nav.html` (tabs: `Users & Shares` · `Groups` · `Traffic & Attack Logs` · `Integrations & Apps` · `Notifications`)
- Modify: `templates/admin.html` (include `_admin_nav.html`)
- Create: `templates/admin_logs.html`, `templates/partials/_admin_logs_table.html`
- Modify: `tests/admin_analytics.rs`

**Routes (all `require_admin`):**
- `GET /admin/logs` — KPI cards (Total Requests, Good vs Bad Traffic %, Attack Requests, 4xx/5xx, Auth Failures), traffic-class bar chart, attack-tag breakdown + Top Offending IPs (one-click filter), Login Analysis & Reporting panel (success/failure/rate-limited by channel, top failed usernames & IPs, recent auth events), and HTMX filter bar (Source: `In-App Live | External Proxy Log | Combined`, Window: `1h|24h|7d|30d`, Traffic Class, Attack Tag, Status family, IP/Path search).
- `GET /admin/logs/table` — HTMX-swappable table fragment with pagination.
- `GET /admin/logs/export?format=csv|json&...` — downloadable export of filtered rows.

**TDD Cycle:**
- Tests: `admin_logs_403_for_non_admin`, `admin_logs_kpis_and_filters`, `admin_logs_external_caddy_json`, `admin_logs_csv_export`, `admin_logs_login_analysis`.
- Red → implement → workspace gate green → commit.

---

### Task B5: Admin Groups Management (`src/web/admin/groups.rs` + `templates/admin_groups.html`)

**Files:**
- Create: `src/web/admin/groups.rs`
- Create: `templates/admin_groups.html`
- Modify: `src/web/admin/mod.rs`, `tests/admin_analytics.rs`

**Routes (all `require_admin`):**
- `GET /admin/groups` — lists all groups with description, member count, active internal share count, and member chips.
- `POST /admin/groups/create` — creates group (`name` validated lowercase alphanumeric/hyphen/underscore, unique → `409` on duplicate).
- `POST /admin/groups/{id}/delete` — deletes group (cascades `group_members` and removes `internal_shares` where `target_type = 'group' AND target_id = id`).
- `POST /admin/groups/{id}/members/add` — adds user (`user_id`, `role: member|manager`) to `group_members`.
- `POST /admin/groups/{id}/members/remove` — removes user from `group_members`.

**TDD Cycle:**
- Tests: `admin_groups_create_add_remove_member_and_delete_cascades_shares`, `admin_groups_403_for_non_admin`.
- Red → implement → workspace gate green → commit.

---

### Task B6: Admin Integrations (Collabora/WOPI Config + Discovery Test + Setup Guide), App Configs & User Notifications

**Files:**
- Create: `src/web/admin/integrations.rs`, `src/web/admin/notifications.rs`
- Create: `templates/admin_integrations.html`, `templates/admin_notifications.html`
- Modify: `src/web/admin/mod.rs`, `tests/admin_analytics.rs`

**Routes (all `require_admin`):**
- `GET /admin/integrations` & `POST /admin/integrations/collabora` & `POST /admin/integrations/collabora/test` & `POST /admin/integrations/apps`:
  - **Collabora Online / WOPI Card:** Configure `collabora_url`, `collabora_public_url`, `collabora_wopi_enabled`, `collabora_allow_insecure_tls`, persisted in `admin_kv` (`key = 'collabora_wopi'`). Shows live **Online / Offline / Unconfigured** status badge, supported extension count, **"Test Discovery Now"** HTMX button (fetches `{collabora_url}/hosting/discovery` and reports status/error inline), plus a collapsible **Quick Setup Guide** (Podman CODE command + Caddy/Apache proxy rules + link to `/help#collabora`).
  - **App & Web UI Configs Card:** Persisted in `admin_kv` (`key = 'app_configs'`): Image Editor max MP, Archive Compression toggle, Default Public Share expiry days, and read-only view of `config.toml` `[branding]` + `external_url`.
- `GET /admin/notifications` & `POST /admin/notifications/send` & `POST /admin/notifications/delete`:
  - Compose notification to `All Active Users` (`user_id = NULL`) or a specific user with severity (`info | warning | alert`), persisted in `user_notifications`, with dispatch history & delete button.

**TDD Cycle:**
- Tests: `admin_integrations_save_collabora_and_app_configs`, `admin_notifications_send_and_delete`.
- Red → implement → workspace gate green → commit.

---

## Phase 2 — Serial Integration, Wiring, Docs & Full Verification (on `main`)

### Task 2.1: Merge Both Parallel Branches
```bash
git checkout main
git merge --no-ff work/web-files-overhaul -m "merge: Agent A web files overhaul, Collabora/WOPI, sharing, and help center"
git merge --no-ff work/admin-analytics-and-stubs -m "merge: Agent B admin traffic/login analytics, groups, integrations, and notifications"
```
Expected: **Zero merge conflicts**.

### Task 2.2: Wire Modules, Routes, Middleware & Auth Telemetry

**Files:**
- Modify: `src/lib.rs`: add `pub mod telemetry;` and `pub mod wopi;`
- Modify: `src/main.rs`:
  1. Initialise `TelemetryHandle` + spawn `telemetry::spawn_writer` and `telemetry::pruner::spawn_pruner`.
  2. Initialise `WopiState::new(config.clone())` and attach `.app_data(web::Data::new(wopi_state.clone()))` + `.app_data(web::Data::new(telemetry_handle.clone()))` + `.wrap(my_jcloud::telemetry::middleware::TrafficTelemetry)`.
  3. Register all new Agent A routes:
     - `POST /files/move`, `POST /files/compress`, `POST /files/image-edit`, `GET /files/office-preview`
     - `GET /files/wopi/open`, `GET /files/wopi/status`
     - `GET /wopi/files/{file_id}`, `POST /wopi/files/{file_id}`, `GET /wopi/files/{file_id}/contents`, `POST /wopi/files/{file_id}/contents`
     - `GET /files/share-targets`, `GET /files/shares-for`, `POST /files/share-internal`, `POST /files/share-internal/revoke`, `GET /files/shared`, `GET /files/shared/download`
     - `GET /help`
  4. Register all new Agent B routes:
     - `GET /admin/logs`, `GET /admin/logs/table`, `GET /admin/logs/export`
     - `GET /admin/groups`, `POST /admin/groups/create`, `POST /admin/groups/{id}/delete`, `POST /admin/groups/{id}/members/add`, `POST /admin/groups/{id}/members/remove`
     - `GET /admin/integrations`, `POST /admin/integrations/collabora`, `POST /admin/integrations/collabora/test`, `POST /admin/integrations/apps`
     - `GET /admin/notifications`, `POST /admin/notifications/send`, `POST /admin/notifications/delete`
- Modify `src/web/login.rs`, `src/auth/app_passwords.rs`, and `src/web/share.rs`:
  - Call `telemetry_handle.record_auth(...)` on login success/failure/rate-limit, WebDAV Basic auth failure, and share-unlock failure.
- Wire `admin::integrations::test_collabora` to call `WopiState::refresh_now` so testing/saving Collabora in Admin immediately flips the live `"Edit File"` button state in the Web UI from greyed-out to active (and vice versa).
- Surface unread `user_notifications` as a dismissible banner in `templates/partials/_topbar.html`.

### Task 2.3: Full Verification Gate, Docs Sync & Worktree Cleanup
1. Run full workspace gate:
   ```bash
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   cargo fmt --check
   ```
   Expected: 100% pass, 0 warnings, fmt clean.
2. Update reference docs (`Last verified: <date> · <hash>`):
   - `docs/reference/ARCHITECTURE.md` (`src/telemetry/`, `src/wopi/`, `src/web/admin/`, `src/web/help.rs`, `templates/partials/`)
   - `docs/reference/DATABASE_SCHEMA.md` (migration `0011_webui_overhaul.sql` tables & indexes)
   - `docs/reference/CONFIG_AND_PODMAN.md` (`[branding]`, `[admin_logs]`, `[integrations]` + Collabora/CODE Podman guide)
   - `docs/STATUS.md` (concise ≤ 100-line snapshot)
3. Run `./scripts/check-docs.sh` → exit 0.
4. Remove merged worktrees (`git worktree remove ../jcloud-files-ui && git worktree remove ../jcloud-admin-logs`).

---

## Risks, Tradeoffs & Guardrails

1. **Sync Client Compatibility (Highest Priority):**
   - Every file mutation (`move`, `compress`, `image-edit`, WOPI `PutFile`) **must** go through `webdav::storage` (`sync_entry` / `sync_subtree` / `remove_metadata` / `propagate_dir_etags` / `snapshot_shares` / `snapshot_memberships`). Never mutate disk without syncing SQLite ETags.
2. **Collabora / WOPI Security & Offline Safety:**
   - WOPI endpoints (`/wopi/files/*`) are called by the Collabora server, not the user's browser — they MUST authenticate exclusively via the HMAC-signed `access_token` (never trusting unauthenticated requests or trusting client-supplied `UserId`), and `CheckFileInfo`/`PutFile` must enforce `can_write` and `wopi_locks`.
   - Discovery checks must have a short timeout (5s) and be cached so an offline Collabora server never slows down `/files`; when offline or unconfigured, "Edit File" stays visibly greyed out with a helpful tooltip.
3. **SQLite Write Contention Under Traffic Spikes:**
   - `TrafficTelemetry` middleware **never** runs a SQLite `INSERT` on the request thread — bounded `mpsc::channel(4096)` + `try_send` + 500ms/200-row batched transactions.
4. **Decompression, Image & Symlink Safety:**
   - Strict caps on Office ZIP/XML (`25 MiB` file / `2 MiB` XML entry) and Image Editor (`32 MiB` / `48 MP`).
   - `.tar.gz` compression must set `follow_symlinks(false)` and track canonical `(dev, ino)` to prevent symlink cycles or jail escapes.
5. **External Log File Permissions:**
   - If `admin_logs.external_log_path` is unreadable or missing, `/admin/logs` degrades gracefully with an inline status notice instead of 500.
6. **Batch 2 Migration Numbering:**
   - If execution starts *before* Hardening Batch 2 merges `0009` and `0010`, renumber `0011_webui_overhaul.sql` accordingly.


---

## Progress tracker

Execution rules: one commit + full gate (`cargo test --workspace` /
`cargo clippy --workspace --all-targets -- -D warnings` / `cargo fmt --check`)
per task; pathspec commits under the repo-local Hermes identity; never
`git add -A`; TDD (RED first) for wire-observable changes; decision protocol =
take the defensible default and record it here. Reference copy of
`.hermes/plans/2026-12-27_182425-web-ui-overhaul-and-admin-analytics.md`
(the original stays gitignored; this copy is the recall artifact).

| Task | Owner | Status | Commit |
|---|---|---|---|
| Phase 0: deps + migration 0011 + config structs + PageContext branding | main | DONE | 874e460 |
| A1: move/copy/delete/rename/restore actions + UI | A | DONE | 8098c92 |
| A2: compress-download | Hermes (A budget exhausted; handler drafted by A) | DONE | a36369d |
| A3: Office preview via Collabora | Hermes (main session) | DONE | 15d2582 |
| A4: image editing | Hermes (main session) | DONE | b78308c |
| A5: WOPI host + discovery | Hermes (main session) | DONE | 90702dc |
| A6: user-to-user sharing + shared-with-me + public shares | Hermes (main session) | DONE | ca83d96 |
| A7: partials + full-viewport branded shell | Hermes (main session) | DONE | d3c7acd |
| A8: full-pane file tree UI (DnD move, chdir, context menu, share modal) | Hermes (main session) | DONE | 1c6eed4 |
| A9: pop-out lightbox + inline image editor | Hermes (main session) | DONE | 7c271b2 |
| A10: help center (GET /help) | Hermes (main session) | DONE | 2598bac |
| B1: telemetry events + queries + retention | B | DONE | ae5265a |
| B2: classifier + backfill | B | DONE | cb23e3f |
| B3: security-event middleware | B | DONE | fc6a0fa |
| B4: admin refactor + traffic/attack/login | B | DONE | 7279f4a |
| B5: groups CRUD + members | B | DONE | ad9bfe4 |
| B6: integrations + notifications | B | DONE | 980c096 |
| B7: docs slice (admin area) | B | DONE | folded into Phase 2.3 — delivered by `ecfc89b` |
| Phase 2: merge + wiring + docs + verification | main | DONE | merges `5ccce22` + `13a513d`; wiring `54fee9f`; docs sync `ecfc89b`; gate 264/0/1 |

**Decisions (append-only):**
- A4: test named `image_edit_rotate_overwrites_and_updates_etag` (spec's `_90_` infix dropped — the rotate value is asserted in-body); HEIC re-encode is JPEG-only (image crate has no HEIC encoder), so HEIC requires save-as-copy per spec.
- A5: WOPI tokens accepted from `?access_token=` and `Authorization: Bearer`; `resolve_access` serves internal-share (user + group, expiry-checked) access for non-owners. PutFile uses the C-4 reserve-then-publish quota discipline; lock TTL 30 min, open-token TTL 4 h. Review fixed three defects before commit: discovery host-rewrite dropped the `/` separator, discovery attribute values were not entity-decoded, and the tamper test forged a payload identical to the signed one (`90702dc`).
- A6: recipients resolve shared paths inside the OWNER's jail, never their own tree; directories are refused with an actionable error rather than silently served. Share downloads go through the same `serve_file` helper as owner downloads (one ETag/304/disposition/CSP/range implementation, audited once). Expired internal shares answer 410 Gone; non-members 404 (no existence leak). Re-sharing the same file+target updates in place via the `UNIQUE (file_id, target_type, target_id)` constraint. The Collabora status snapshot is taken once per listing request (TTL-cached) so tree/meta enrichment never re-probes Collabora per entry. `wopi_reason` grey-out strings are computed server-side (`"Collabora Online is not configured"` / `"Collabora Online is currently offline"`) so the UI never guesses (`ca83d96`).
- A7: askama does not forward a child template's block override through an `{% include %}` — an included partial renders its own block defaults (verified with a throwaway probe, since deleted). The breadcrumb block and the adjacent mobile menu button therefore stay in `base.html`; the topbar partial holds the right-hand controls only. The shell is `h-dvh overflow-hidden` with per-page scrolling; the `main_class` block is the opt-out hook (default = centered reading column, files.html = fill-the-pane). Note for future template authors: askama parses `{% ... %}` tags inside HTML comments too — keep literal tag syntax out of comments (`d3c7acd`).
- Phase 2.2/2.3: `record_basic_auth_failure` takes a channel argument — the UI extractor records `web_login`, the DAV extractor `webdav_basic` (sync clients must not pollute the browser-login metric); documented in the function rustdoc. Telemetry-handle absence is a silent no-op; cookie-bearer share continuations are not recorded (only explicit plaintext unlocks). The `admin_analytics` harness registers `WopiState` because `save_collabora` now takes it as an extractor — the harness mirrors `main.rs` rather than weakening production code. Audit note: the session transcript masker rewrites `password=<value>` literals to `password=***`, which once made a wiring test submit `***` as the password; the fixture secrets in `tests/phase2_wiring.rs` are built from chr codes in-file for that reason. Gate at `54fee9f`: 264 passed / 0 failed / 1 ignored; clippy + fmt clean.
