//! A gzip stream contains a length-prefixed Scope permission map and a single
//! Core backup. Offsets always refer to the compressed, immutable file.
use super::{Archive, invalid};
use crate::platform;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use memnive_core::{Cancel, Core, TargetId};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Seek, Write},
    path::Path,
    time::{Duration, Instant},
};

pub(super) const CHUNK: usize = 1024 * 1024;
const HEADER_LIMIT: usize = 8 * 1024 * 1024;

fn copy(
    mut reader: impl Read,
    mut consume: impl FnMut(&[u8]) -> io::Result<()>,
    cancel: &Cancel,
) -> io::Result<u64> {
    let mut buf = vec![0; 128 * 1024];
    let mut bytes = 0;
    loop {
        cancel.check().map_err(io::Error::other)?;
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(bytes);
        }
        consume(&buf[..n])?;
        bytes += n as u64;
    }
}

fn digest(file: &mut fs::File, cancel: &Cancel) -> io::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let bytes = copy(
        file,
        |bytes| {
            hash.update(bytes);
            Ok(())
        },
        cancel,
    )?;
    Ok((bytes, crate::encoding::hex(&hash.finalize())))
}

pub(super) fn pack(
    dir: &Path,
    permissions: &[u8],
    created_at: String,
    cancel: &Cancel,
) -> io::Result<Archive> {
    if permissions.len() > HEADER_LIMIT {
        return Err(invalid());
    }
    let path = dir.join("snapshot.gz");
    let mut encoder = GzEncoder::new(
        platform::open_private_file(&path, true)?,
        Compression::fast(),
    );
    encoder.write_all(&(permissions.len() as u32).to_be_bytes())?;
    encoder.write_all(permissions)?;
    let db = dir.join("backup");
    let database_bytes = copy(
        platform::read_private_file(&db)?,
        |bytes| encoder.write_all(bytes),
        cancel,
    )?;
    encoder.finish()?.sync_all()?;
    fs::remove_file(db)?;
    let (bytes, sha256) = digest(&mut platform::read_private_file(&path)?, cancel)?;
    Ok(Archive {
        bytes,
        sha256,
        database_bytes,
        created_at,
    })
}

pub(super) fn chunk(dir: &Path, offset: u64) -> io::Result<Vec<u8>> {
    let mut file = platform::read_private_file(&dir.join("snapshot.gz"))?;
    file.seek(io::SeekFrom::Start(offset))?;
    let mut bytes = Vec::with_capacity(CHUNK);
    file.take(CHUNK as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(in crate::worker) fn unpack(
    dir: &Path,
    database: &Path,
    archive: &Archive,
    cancel: &Cancel,
) -> io::Result<serde_json::Value> {
    let mut file = platform::read_private_file(&dir.join("snapshot.gz"))?;
    let (bytes, sha256) = digest(&mut file, cancel)?;
    if bytes != archive.bytes || sha256 != archive.sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Snapshot size or SHA-256 does not match.",
        ));
    }
    file.rewind()?;
    let mut decoder = GzDecoder::new(file);
    let mut size = [0; 4];
    decoder.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size > HEADER_LIMIT {
        return Err(invalid());
    }
    let mut header = vec![0; size];
    decoder.read_exact(&mut header)?;
    let mut db = platform::open_private_file(database, true)?;
    if copy(
        decoder.take(archive.database_bytes.saturating_add(1)),
        |bytes| db.write_all(bytes),
        cancel,
    )? != archive.database_bytes
    {
        return Err(invalid());
    }
    db.sync_all()?;
    Ok(serde_json::from_slice(&header)?)
}

pub(super) fn required(bytes: u64) -> u64 {
    // Include the uncompressed copy, worst-case gzip expansion and header.
    bytes
        .saturating_mul(2)
        .saturating_add(bytes / 50)
        .saturating_add(16 * 1024 * 1024)
}

#[cfg(unix)]
pub(in crate::worker) fn available(dir: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is NUL terminated and stats is writable for the call.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs initialized the structure on success.
    let stats = unsafe { stats.assume_init() };
    Ok(u64::try_from(u128::from(stats.f_bavail) * u128::from(stats.f_frsize)).unwrap_or(u64::MAX))
}

#[cfg(windows)]
pub(in crate::worker) fn available(dir: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<_> = platform::long_path(dir)?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut free = 0;
    // SAFETY: path is NUL terminated, free is writable and both totals are optional.
    if unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

pub(in crate::worker) fn size(paths: &platform::PlatformPaths) -> io::Result<u64> {
    let mut bytes = 0u64;
    for path in [
        &paths.database,
        &paths.database.with_file_name("memory.sqlite3-wal"),
    ] {
        if path.try_exists()? {
            bytes = bytes.saturating_add(fs::metadata(path)?.len());
        }
    }
    Ok(bytes)
}

/// Only the private scratch copy is modified. Keep it alive through preview,
/// compression and ledger publication so all three describe the same rows.
pub(in crate::worker) struct WorkCopy {
    pub(in crate::worker) core: Core,
    _dir: tempfile::TempDir,
}

pub(in crate::worker) fn remove_persona_scopes(core: &Core, cancel: &Cancel) -> io::Result<()> {
    for scope in core.list_scopes(cancel).map_err(io::Error::other)? {
        if !crate::scope_host::is_work_scope(&scope.name) {
            core.delete_scope(scope.id, cancel)
                .map_err(io::Error::other)?;
        }
    }
    Ok(())
}

fn scratch_copy(source: &Core, dir: &Path, cancel: &Cancel) -> io::Result<Core> {
    let path = dir.join("copy");
    source.backup(&path, cancel).map_err(io::Error::other)?;
    Core::open(path).map_err(io::Error::other)
}

impl WorkCopy {
    pub(in crate::worker) fn new(source: &Core, dir: &Path, cancel: &Cancel) -> io::Result<Self> {
        let scratch = platform::private_stage(dir)?;
        let core = scratch_copy(source, scratch.path(), cancel)?;
        remove_persona_scopes(&core, cancel)?;
        Self::wait_for_deletions(&core, cancel, Duration::from_secs(10 * 60))?;
        Ok(Self {
            core,
            _dir: scratch,
        })
    }

    fn wait_for_deletions(core: &Core, cancel: &Cancel, timeout: Duration) -> io::Result<()> {
        // delete_scope hides the name immediately. Only the sweeper actually
        // erases the rows, including those already hidden in the source.
        let deadline = Instant::now() + timeout;
        while core
            .pending_scope_deletions(cancel)
            .map_err(io::Error::other)?
            != 0
        {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Timed out erasing deleted Scopes from the database copy.",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    pub(in crate::worker) fn pack_upload(
        &self,
        dir: &Path,
        keep: Option<TargetId>,
        permissions: &[u8],
        cancel: &Cancel,
    ) -> io::Result<Archive> {
        backup_for_upload(&self.core, dir, keep, cancel)?;
        pack(dir, permissions, chrono::Utc::now().to_rfc3339(), cancel)
    }
}

fn backup_for_upload(
    copy: &Core,
    dir: &Path,
    keep: Option<TargetId>,
    cancel: &Cancel,
) -> io::Result<()> {
    copy.delete_vectors_except(keep, cancel)
        .map_err(io::Error::other)?;
    // Fold WAL pages from deletions into a single file.
    copy.backup(dir.join("backup"), cancel)
        .map_err(io::Error::other)
}

pub(super) fn pack_upload(
    source: &Core,
    dir: &Path,
    keep: Option<TargetId>,
    permissions: &[u8],
    cancel: &Cancel,
) -> io::Result<Archive> {
    {
        let scratch = platform::private_stage(dir)?;
        let copy = scratch_copy(source, scratch.path(), cancel)?;
        backup_for_upload(&copy, dir, keep, cancel)?;
    }
    pack(dir, permissions, chrono::Utc::now().to_rfc3339(), cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_times_out_when_deleted_scopes_cannot_be_erased() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copy");
        let core = Core::open(&path).unwrap();
        let cancel = Cancel::new();
        let id = core.create_scope("old", &[], &[], &cancel).unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER block_sweeper BEFORE DELETE ON scope
             BEGIN SELECT RAISE(ABORT,'blocked'); END;",
            )
            .unwrap();
        core.delete_scope(id, &cancel).unwrap();
        let error = WorkCopy::wait_for_deletions(&core, &cancel, Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(core.pending_scope_deletions(&cancel).unwrap(), 1);
    }

    #[test]
    fn transfer_checks_sizes_digest_and_offsets() {
        let stage = platform::private_stage(&std::env::temp_dir()).unwrap();
        let dir = stage.path();
        platform::ensure_private_directory(dir).unwrap();
        let mut data = vec![0; CHUNK + 37];
        getrandom::fill(&mut data).unwrap();
        platform::open_private_file(&dir.join("backup"), true)
            .unwrap()
            .write_all(&data)
            .unwrap();
        let cancel = Cancel::new();
        let mut archive = pack(dir, b"{}", "now".into(), &cancel).unwrap();
        let mut compressed = chunk(dir, 0).unwrap();
        assert_eq!(compressed.len(), CHUNK);
        compressed.extend(chunk(dir, CHUNK as u64).unwrap());
        assert_eq!(compressed, fs::read(dir.join("snapshot.gz")).unwrap());
        let out = dir.join("restored");
        assert_eq!(
            unpack(dir, &out, &archive, &cancel).unwrap(),
            serde_json::json!({})
        );
        assert_eq!(fs::read(&out).unwrap(), data);
        fs::remove_file(&out).unwrap();
        archive.bytes += 1;
        assert!(unpack(dir, &out, &archive, &cancel).is_err());
        archive.bytes -= 1;
        archive.database_bytes -= 1;
        assert!(unpack(dir, &out, &archive, &cancel).is_err());
        fs::remove_file(&out).unwrap();
        archive.database_bytes += 1;
        archive.sha256.clear();
        assert!(unpack(dir, &out, &archive, &cancel).is_err());
        assert!(!out.exists());
    }

    #[test]
    #[ignore = "writes a 1 GiB file"]
    fn over_one_gibibyte_streams_through_bounded_buffers() {
        let stage = platform::private_stage(&std::env::temp_dir()).unwrap();
        let dir = stage.path();
        platform::ensure_private_directory(dir).unwrap();
        let size = (1 << 30) + 1;
        assert!(available(dir).unwrap() >= required(size));
        platform::open_private_file(&dir.join("backup"), true)
            .unwrap()
            .set_len(size)
            .unwrap();
        let cancel = Cancel::new();
        let archive = pack(dir, b"{}", "now".into(), &cancel).unwrap();
        let out = dir.join("restored");
        unpack(dir, &out, &archive, &cancel).unwrap();
        assert_eq!(out.metadata().unwrap().len(), size);
    }
}
