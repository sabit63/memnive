use super::{Result, fail, io, open_beneath, safe};
use rusqlite::{Connection, OpenFlags, OptionalExtension, config::DbConfig, limits::Limit};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    path::Path,
};

const DB: &str = "conversation_summaries.db";
const MAX_DB_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ROWS: usize = 100_000;
const MAX_ROW_BYTES: i32 = 64 * 1024;

pub(super) struct Conversation {
    pub id: String,
    pub directory: String,
}

fn busy_if_missing(reason: String) -> String {
    if reason == "SOURCE_MISSING" {
        fail("SOURCE_BUSY")
    } else {
        reason
    }
}

fn sidecar(root: &Path, name: &str) -> Result<bool> {
    let path = root.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            safe(&meta, false)?;
            open_beneath(root, &path).map_err(busy_if_missing)?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io(&e)),
    }
}

fn sidecars(root: &Path) -> Result<(bool, bool)> {
    Ok((
        sidecar(root, "conversation_summaries.db-wal")?,
        sidecar(root, "conversation_summaries.db-shm")?,
    ))
}

pub(super) fn bounded(
    mut file: File,
    limit: u64,
    excess: &str,
    check: &impl Fn() -> Result<()>,
    mut accept: impl FnMut(&[u8]),
) -> Result<()> {
    if file.metadata().map_err(|e| io(&e))?.len() > limit {
        return Err(fail(excess));
    }
    let mut buffer = [0; 64 * 1024];
    let mut size = 0u64;
    loop {
        check()?;
        let n = file.read(&mut buffer).map_err(|e| io(&e))?;
        if n == 0 {
            return Ok(());
        }
        size += n as u64;
        if size > limit {
            return Err(fail(excess));
        }
        accept(&buffer[..n]);
    }
}

fn directory(uris: &str) -> Option<String> {
    let uris: Vec<serde_json::Value> = serde_json::from_str(uris).ok()?;
    let uri = uris.first()?.as_str()?;
    let location = uri.strip_prefix("file://")?;
    if !location.contains('/') {
        return None;
    }
    let path = url::Url::parse(uri).ok()?.to_file_path().ok()?;
    if !path.is_absolute() {
        return None;
    }
    path.into_os_string()
        .into_string()
        .ok()
        .filter(|path| !path.contains('\0'))
}

fn snapshot(
    root: &Path,
    path: &Path,
    file: File,
    check: &impl Fn() -> Result<()>,
    between_reads: &mut impl FnMut(&Path),
) -> Result<Vec<u8>> {
    let hash = |file| {
        let mut digest = Sha256::new();
        bounded(file, MAX_DB_BYTES, "SOURCE_BUSY", check, |part| {
            digest.update(part);
        })?;
        Ok::<_, String>(digest.finalize())
    };
    let reopen = || open_beneath(root, path).map_err(busy_if_missing);
    let before = hash(file)?;
    let mut bytes = Vec::new();
    bounded(reopen()?, MAX_DB_BYTES, "SOURCE_BUSY", check, |part| {
        bytes.extend_from_slice(part);
    })?;
    between_reads(path);
    if before != hash(reopen()?)?
        || before != Sha256::digest(&bytes)
        || sidecars(root)? != (false, false)
    {
        return Err(fail("SOURCE_BUSY"));
    }
    // Standalone WAL images must use the rollback journal format for deserialize.
    if bytes.get(18..20) == Some(&[2, 2]) {
        bytes[18..20].fill(1);
    }
    Ok(bytes)
}

pub(super) fn conversations(
    root: &Path,
    check: &impl Fn() -> Result<()>,
    between_reads: &mut impl FnMut(&Path),
) -> Result<Vec<Result<Conversation>>> {
    let path = root.join(DB);
    safe(&fs::symlink_metadata(&path).map_err(|e| io(&e))?, false)?;
    let (wal, shm) = sidecars(root)?;
    let file =
        open_beneath(root, &path).map_err(|e| if wal || shm { busy_if_missing(e) } else { e })?;
    if file.metadata().map_err(|e| io(&e))?.len() > MAX_DB_BYTES {
        return Err(fail("FILE_INVALID"));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = if wal {
        let mut uri = url::Url::from_file_path(&path).map_err(|()| fail("SOURCE_UNSAFE"))?;
        uri.set_query(Some("mode=ro"));
        Connection::open_with_flags(
            uri.as_str(),
            flags | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| fail("SOURCE_BUSY"))?
    } else {
        if shm {
            return Err(fail("SOURCE_BUSY"));
        }
        let bytes = snapshot(root, &path, file, check, between_reads)?;
        let mut db = Connection::open_in_memory_with_flags(flags).map_err(|_| fail("DB_FAILED"))?;
        db.deserialize_read_exact(rusqlite::MAIN_DB, bytes.as_slice(), bytes.len(), true)
            .map_err(|_| fail("FILE_INVALID"))?;
        db
    };
    read_rows(&db, wal, check)
}

fn read_rows(
    db: &Connection,
    wal: bool,
    check: &impl Fn() -> Result<()>,
) -> Result<Vec<Result<Conversation>>> {
    let error = |e: rusqlite::Error| {
        if wal && e.sqlite_error_code() != Some(rusqlite::ErrorCode::TooBig) {
            fail("SOURCE_BUSY")
        } else {
            fail("FILE_INVALID")
        }
    };
    db.busy_timeout(std::time::Duration::ZERO).map_err(error)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(error)?;
    db.execute_batch(
        "PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA cell_size_check=ON; BEGIN",
    )
    .map_err(error)?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_ROW_BYTES)
        .map_err(error)?;
    let pages: u32 = db
        .query_row("PRAGMA main.page_count", [], |r| r.get(0))
        .map_err(error)?;
    let page_size: u32 = db
        .query_row("PRAGMA main.page_size", [], |r| r.get(0))
        .map_err(error)?;
    if u64::from(pages) * u64::from(page_size) > MAX_DB_BYTES {
        return Err(fail("FILE_INVALID"));
    }
    let kind = db
        .query_row(
            "PRAGMA main.table_list('conversation_summaries')",
            [],
            |row| row.get::<_, String>(2),
        )
        .optional()
        .map_err(error)?;
    if kind.as_deref() != Some("table") {
        return Err(fail("FILE_INVALID"));
    }
    let mut query = db
        .prepare(
            "SELECT conversation_id, workspace_uris, parent_conversation_id
         FROM main.conversation_summaries LIMIT ?1",
        )
        .map_err(error)?;
    let mut rows = query.query([MAX_ROWS as i64 + 1]).map_err(error)?;
    let mut conversations = Vec::new();
    while let Some(row) = rows.next().map_err(error)? {
        check()?;
        if conversations.len() == MAX_ROWS {
            return Err(fail("FILE_INVALID"));
        }
        let text = |column| -> Result<&str> {
            Ok(row
                .get_ref(column)
                .map_err(error)?
                .as_str_or_null()
                .map_err(|_| fail("FILE_INVALID"))?
                .unwrap_or_default())
        };
        let (id, uris, parent) = (text(0)?, text(1)?, text(2)?);
        if id.len() + uris.len() + parent.len() > MAX_ROW_BYTES as usize {
            return Err(fail("FILE_INVALID"));
        }
        let item = if !parent.is_empty() {
            Err(fail("CHILD_TASK"))
        } else if Path::new(id).file_name() != Some(id.as_ref())
            || id.is_empty()
            || id.contains('\0')
        {
            Err(fail("FILE_INVALID"))
        } else {
            directory(uris)
                .map(|directory| Conversation {
                    id: id.into(),
                    directory,
                })
                .ok_or_else(|| fail("LAUNCH_DIRECTORY_UNKNOWN"))
        };
        conversations.push(item);
    }
    Ok(conversations)
}
