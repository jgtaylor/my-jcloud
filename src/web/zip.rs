//! Streaming ZIP archive encoder for folder shares.
//!
//! Builds a stored (uncompressed) ZIP over a `Stream` of directory-entry
//! bytes, so a shared-folder download never buffers the whole tree in
//! memory: entries are emitted as the walk produces them, the central
//! directory is appended when the stream ends, and the whole thing is a
//! `Stream<Item = Bytes>` actix can serve directly.

use std::{
    fs::Metadata,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    task::{Context, Poll},
};

use actix_web::web::Bytes;
use futures_core::stream::Stream;

/// Chunk size for zip payload streaming.
const ZIP_CHUNK: usize = 64 * 1024;

/// Central-directory record for one archived file.
struct ZipCentral {
    name: String,
    crc: u32,
    size: u64,
    offset: u64,
    mtime: std::time::SystemTime,
    mode: u32,
}

/// Bridges the zip-writer thread into actix's streaming body: chunks arrive
/// on a bounded mpsc channel and map to `io::Result<Bytes>` — the exact item
/// shape `HttpResponseBuilder::streaming` consumes (same as
/// `tokio_util::io::ReaderStream`).
pub(crate) struct ChannelStream(pub(crate) tokio::sync::mpsc::Receiver<Vec<u8>>);

impl Stream for ChannelStream {
    type Item = io::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut()
            .0
            .poll_recv(cx)
            .map(|received| received.map(|value| io::Result::Ok(Bytes::from(value))))
    }
}

/// Write the complete STORE-only zip of `root` into `tx`, then the central
/// directory and EOCD. Returns `Ok(())` early when the receiver is dropped
/// (client disconnected mid-download).
pub(crate) fn zip_tree(root: &Path, mut tx: tokio::sync::mpsc::Sender<Vec<u8>>) -> io::Result<()> {
    let mut central: Vec<ZipCentral> = Vec::new();
    let mut written: u64 = 0;
    zip_walk(root, "", &mut central, &mut tx, &mut written)?;

    let cd_start = written;
    for record in &central {
        let blob = central_entry(record);
        let len = blob.len() as u64;
        if tx.blocking_send(blob).is_err() {
            return Ok(());
        }
        written += len;
    }
    let cd_size = written - cd_start;

    let zip64 = central.len() > 0xFFFF || written > u32::MAX as u64 || cd_start > u32::MAX as u64;
    if zip64 {
        // ZIP64 end-of-central-directory record (56 bytes).
        let mut record = Vec::with_capacity(56);
        record.extend_from_slice(&0x06064b50u32.to_le_bytes());
        record.extend_from_slice(&44u64.to_le_bytes()); // size of this record's data
        record.extend_from_slice(&45u16.to_le_bytes()); // version made by (4.5)
        record.extend_from_slice(&45u16.to_le_bytes()); // version needed (4.5)
        record.extend_from_slice(&0u32.to_le_bytes()); // this disk
        record.extend_from_slice(&0u32.to_le_bytes()); // central-directory start disk
        record.extend_from_slice(&(central.len() as u64).to_le_bytes());
        record.extend_from_slice(&(central.len() as u64).to_le_bytes());
        record.extend_from_slice(&cd_size.to_le_bytes());
        record.extend_from_slice(&cd_start.to_le_bytes());
        let zip64_eocd_offset = written;
        if tx.blocking_send(record).is_err() {
            return Ok(());
        }

        // ZIP64 end-of-central-directory locator (20 bytes).
        let mut locator = Vec::with_capacity(20);
        locator.extend_from_slice(&0x07064b50u32.to_le_bytes());
        locator.extend_from_slice(&0u32.to_le_bytes()); // disk carrying the zip64 record
        locator.extend_from_slice(&zip64_eocd_offset.to_le_bytes());
        locator.extend_from_slice(&1u32.to_le_bytes()); // total disks
        if tx.blocking_send(locator).is_err() {
            return Ok(());
        }
    }

    // End-of-central-directory record (22 bytes); overflow fields are
    // clamped and carry their real values in the ZIP64 record above.
    let entries = central.len().min(0xFFFF) as u16;
    let mut eocd = Vec::with_capacity(22);
    eocd.extend_from_slice(&0x06054b50u32.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes()); // this disk
    eocd.extend_from_slice(&0u16.to_le_bytes()); // central-directory start disk
    eocd.extend_from_slice(&entries.to_le_bytes());
    eocd.extend_from_slice(&entries.to_le_bytes());
    eocd.extend_from_slice(&if zip64 { u32::MAX } else { cd_size as u32 }.to_le_bytes());
    eocd.extend_from_slice(&if zip64 { u32::MAX } else { cd_start as u32 }.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes()); // comment length
    if tx.blocking_send(eocd).is_err() {
        return Ok(());
    }
    Ok(())
}

/// Recursively archive the files under `dir` (symlinks skipped). Directories
/// need no entries of their own — zip readers reconstruct them from the
/// stored paths.
fn zip_walk(
    dir: &Path,
    prefix: &str,
    central: &mut Vec<ZipCentral>,
    tx: &mut tokio::sync::mpsc::Sender<Vec<u8>>,
    written: &mut u64,
) -> io::Result<()> {
    let read = std::fs::read_dir(dir)?;
    let mut paths: Vec<PathBuf> = read.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let zip_name = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        // `symlink_metadata`: a symlink is archived as-is, never followed —
        // loop-proof and cheap.
        let sym = std::fs::symlink_metadata(&path)?;
        if sym.is_symlink() {
            continue;
        }
        if sym.is_dir() {
            zip_walk(&path, &zip_name, central, tx, written)?;
            continue;
        }
        if !sym.is_file() {
            continue;
        }
        let meta = std::fs::metadata(&path)?;
        let offset = *written;

        let header = local_header(&zip_name, &meta);
        let header_len = header.len() as u64;
        if tx.blocking_send(header).is_err() {
            return Ok(());
        }
        *written += header_len;

        let mut file = std::fs::File::open(&path)?;
        let mut hasher = crc32fast::Hasher::new();
        let mut buf = vec![0u8; ZIP_CHUNK];
        let mut total: u64 = 0;
        use std::io::Read;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total += n as u64;
            *written += n as u64;
            if tx.blocking_send(buf[..n].to_vec()).is_err() {
                return Ok(());
            }
        }

        let crc = hasher.finalize();
        let descriptor = data_descriptor(crc, total);
        let descriptor_len = descriptor.len() as u64;
        if tx.blocking_send(descriptor).is_err() {
            return Ok(());
        }
        *written += descriptor_len;

        central.push(ZipCentral {
            name: zip_name,
            crc,
            size: total,
            offset,
            mtime: meta.modified().unwrap_or(std::time::UNIX_EPOCH),
            mode: unix_mode(&meta),
        });
    }
    Ok(())
}

/// Local-file header (30 bytes + name + optional zip64 extra). Sizes live in
/// the data descriptor after the payload (flag bit 3), so the header is
/// written before the file is read.
fn local_header(name: &str, meta: &Metadata) -> Vec<u8> {
    let len = meta.len();
    let zip64 = len > u32::MAX as u64;
    let name_bytes = name.as_bytes();
    let mut extra: Vec<u8> = Vec::new();
    if zip64 {
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&16u16.to_le_bytes());
        extra.extend_from_slice(&len.to_le_bytes());
        extra.extend_from_slice(&len.to_le_bytes());
    }
    let mut out = Vec::with_capacity(30 + name_bytes.len() + extra.len());
    out.extend_from_slice(&0x04034b50u32.to_le_bytes());
    out.extend_from_slice(&if zip64 { 45u16 } else { 20u16 }.to_le_bytes()); // version needed
    out.extend_from_slice(&0x0008u16.to_le_bytes()); // flags: data descriptor
    out.extend_from_slice(&0u16.to_le_bytes()); // method: store
    let (date, time) = dos_datetime(meta);
    out.extend_from_slice(&time.to_le_bytes());
    out.extend_from_slice(&date.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // CRC lives in the descriptor
    if zip64 {
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    } else {
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(&(len as u32).to_le_bytes());
    }
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&extra);
    out
}

/// Data descriptor written after each file's payload (flag bit 3).
fn data_descriptor(crc: u32, len: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&0x08074b50u32.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    if len > u32::MAX as u64 {
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    } else {
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(&(len as u32).to_le_bytes());
    }
    out
}

/// Central-directory entry (46 bytes + name + optional zip64 extra).
fn central_entry(record: &ZipCentral) -> Vec<u8> {
    let zip64 = record.size > u32::MAX as u64 || record.offset > u32::MAX as u64;
    let name_bytes = record.name.as_bytes();
    let mut extra: Vec<u8> = Vec::new();
    if zip64 {
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&24u16.to_le_bytes());
        extra.extend_from_slice(&record.offset.to_le_bytes());
        extra.extend_from_slice(&record.size.to_le_bytes());
        extra.extend_from_slice(&record.size.to_le_bytes());
    }
    let mut out = Vec::with_capacity(46 + name_bytes.len() + extra.len());
    out.extend_from_slice(&0x02014b50u32.to_le_bytes());
    out.extend_from_slice(&0x0314u16.to_le_bytes()); // version made by: unix 3.x
    out.extend_from_slice(&if zip64 { 45u16 } else { 20u16 }.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method: store
    let (date, time) = dos_datetime_from(&record.mtime);
    out.extend_from_slice(&time.to_le_bytes());
    out.extend_from_slice(&date.to_le_bytes());
    out.extend_from_slice(&record.crc.to_le_bytes());
    if zip64 {
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    } else {
        out.extend_from_slice(&(record.size as u32).to_le_bytes());
        out.extend_from_slice(&(record.size as u32).to_le_bytes());
    }
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length
    out.extend_from_slice(&0u16.to_le_bytes()); // start disk
    out.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
    out.extend_from_slice(&((record.mode << 16) | 0x20).to_le_bytes()); // unix mode + archive bit
    if zip64 {
        out.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    } else {
        out.extend_from_slice(&(record.offset as u32).to_le_bytes());
    }
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&extra);
    out
}

/// DOS date/time pair for a filesystem timestamp (clamped to 1980–2107, the
/// representable range; earlier files are stored as 1980-01-01).
fn dos_datetime(meta: &Metadata) -> (u16, u16) {
    dos_datetime_from(&meta.modified().unwrap_or(std::time::UNIX_EPOCH))
}

fn dos_datetime_from(mtime: &std::time::SystemTime) -> (u16, u16) {
    use chrono::{Datelike, Timelike};
    let epoch = mtime
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let Some(dt) = chrono::DateTime::<chrono::Utc>::from_timestamp(epoch, 0) else {
        return (1, 0); // 1980-01-01 midnight
    };
    let year = dt.year().clamp(1980, 2107) as u16;
    let date = ((year - 1980) << 9) | ((dt.month() as u16) << 5) | dt.day() as u16;
    let time = (dt.hour() as u16) << 11 | (dt.minute() as u16) << 5 | (dt.second() as u16 / 2);
    (date, time)
}

#[cfg(unix)]
fn unix_mode(meta: &Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    meta.mode() & 0xFFFF
}

#[cfg(not(unix))]
fn unix_mode(_meta: &Metadata) -> u32 {
    0o644
}
