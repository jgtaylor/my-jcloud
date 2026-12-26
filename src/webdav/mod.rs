//! WebDAV surface: request handlers, the storage layer (path jail, etags,
//! quota, metadata index) and the soft-delete trashbin backend.
pub mod albums;
pub mod handlers;
pub mod proppatch;
pub mod reports;
pub mod storage;
pub mod trashbin;
