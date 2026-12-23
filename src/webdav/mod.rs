//! WebDAV surface: request handlers, the storage layer (path jail, etags,
//! quota, metadata index) and the soft-delete trashbin backend.
pub mod handlers;
pub mod storage;
pub mod trashbin;
