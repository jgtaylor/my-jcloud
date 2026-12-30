//! WebDAV surface: request handlers, the storage layer (path jail, etags,
//! quota, metadata index) and the soft-delete trashbin backend.
pub mod albums;
pub mod handlers;
pub mod locking;
pub mod proppatch;
pub mod reports;
pub mod storage;
pub mod trashbin;
pub mod versions;

/// Canonical `<oc:id>` / `OC-FileID` value for a `files_metadata` row:
/// the file id zero-padded to eight digits with the instance id appended
/// — `00000007oc9l3j5ur4db`.
///
/// Every client consumes exactly this shape:
/// - the desktop client maps `<oc:id>` to `RemoteInfo.fileId`
///   (`discoveryphase.cpp`) and reads the same value from the `OC-FileID`
///   response header (`propagateremotemkdir.cpp`);
/// - the iOS client stores it and recovers the file id with
///   `NCUtility.splitOcId`, which splits on `"oc"` and requires exactly
///   two parts — the album photo tap guard (`PhotosGridView.swift`)
///   fails silently otherwise (the 2026-12-27 "try again later" banner);
/// - Nextcloud's own wire format (`SyncJournalDb::formatDavFileIdPrefix`,
///   `minimumDavFileIdWidth = 8`): the padding is a floor — longer ids
///   pass through whole.
///
/// All emitters (tree PROPFIND, SEARCH, album-member PROPFIND, the
/// assembly `OC-FileID` header) route through this so they cannot drift
/// apart again. An empty `instance_id` degrades to the bare padded id.
pub fn dav_oc_id(file_id: i64, instance_id: &str) -> String {
    format!("{file_id:08}{instance_id}")
}

/// Sentinel file id for entries with no `files_metadata` row — the files
/// tree root, staging entries, on-disk stragglers between re-indexes.
///
/// Real-NC parity: its `Node::getId()` falls back to `-1` when the file
/// cache has no entry, and `getDavFileId(-1)` emits `-0000001{instance_id}`.
/// The value must keep the `{8-char numeric}{instance_id}` shape on every
/// client: Android 35.x `OCFile.getLocalId()` parses
/// `remoteId.substring(0, 8)` as a `Long` whenever the value exceeds 8
/// characters (the 2026-12-30 on-device crash — the old `root-{username}`
/// sentinel produced `NumberFormatException: For input string: "root-mil"`
/// inside `RefreshFolderOperation`). `-1` also never collides with a real
/// (positive, auto-increment) file id.
pub(crate) const UNINDEXED_SENTINEL_FILE_ID: i64 = -1;
