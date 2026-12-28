#![warn(missing_docs)]
//! `my-jcloud` — a lightweight, Nextcloud-compatible cloud storage server.
//!
//! Single-binary delivery: askama templates and `sqlx::migrate!` migrations
//! are embedded into the binary; user files live on disk under
//! `<data_dir>/users/<username>/files/` with SQLite as the metadata index.
//!
//! Module map: `api/` (status/OCS discovery endpoints), `auth/` (users,
//! passwords, sessions, Login Flow v2, app passwords, proxy-header
//! identity), `config/` (figment + `MYJCLOUD_*` env), `db/` (pool +
//! migrations), `error.rs` (`AppError`), `ssh_rsync/` (embedded SSH rsync
//! server), `telemetry/` (non-blocking access/auth event ingestion, traffic
//! classification, retention pruning), `web/` (server-rendered UI),
//! `webdav/` (WebDAV handlers, storage layer, trashbin backend).
pub mod api;
pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod ssh_rsync;
pub mod telemetry;
pub mod web;
pub mod webdav;
pub mod wopi;
