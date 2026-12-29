//! Transfer history follows the upstream database across registrations and local restores.
use crate::platform::{self, PlatformPaths};
use rusqlite::{Connection, OptionalExtension, params};
use std::io;
use uuid::Uuid;

pub struct TransferLedger {
    db: Connection,
    database: Uuid,
}

const FILE: &str = "worker-transfers.v1.sqlite";

impl TransferLedger {
    #[cfg(feature = "cli")]
    pub(crate) fn check_database(&self, database: Uuid) -> io::Result<()> {
        if self.database != database {
            return Err(io::Error::other(
                "Transfer history belongs to a different upstream database.",
            ));
        }
        Ok(())
    }

    pub fn existing(paths: &PlatformPaths, database: Uuid) -> io::Result<Option<Self>> {
        if !paths.root.join(FILE).try_exists()? {
            return Ok(None);
        }
        Self::open(paths, database).map(Some)
    }

    pub fn has_history(&self) -> rusqlite::Result<bool> {
        self.db.prepare("SELECT 1 FROM memories WHERE db=?1 UNION ALL SELECT 1 FROM in_flight WHERE db=?1 UNION ALL SELECT 1 FROM scopes WHERE db=?1 LIMIT 1")?
            .exists([self.database.as_bytes()])
    }

    pub fn open(paths: &PlatformPaths, database: Uuid) -> io::Result<Self> {
        let path = paths.root.join(FILE);
        platform::ensure_private_directory(&paths.root)?;
        match platform::open_private_file(&path, true) {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                platform::read_private_file(&path)?;
            }
            Err(e) => return Err(e),
        }
        let db = Connection::open(path).map_err(io::Error::other)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS memories (
            db BLOB NOT NULL, original BLOB NOT NULL, PRIMARY KEY(db,original)) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS in_flight (
            db BLOB NOT NULL, original BLOB NOT NULL, PRIMARY KEY(db,original)) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS scopes (
            db BLOB NOT NULL, local BLOB NOT NULL, upstream BLOB NOT NULL,
            PRIMARY KEY(db,local)) WITHOUT ROWID;",
        )
        .map_err(io::Error::other)?;
        Ok(Self { db, database })
    }

    // Uploads must not retry uncertain saves, even after a restart.
    pub fn contains(&self, original: Uuid) -> rusqlite::Result<bool> {
        self.db
            .prepare_cached("SELECT 1 FROM memories WHERE db=?1 AND original=?2 UNION ALL SELECT 1 FROM in_flight WHERE db=?1 AND original=?2")?
            .exists(params![self.database.as_bytes(), original.as_bytes()])
    }

    // Only an acknowledged transfer can be discounted when replacing local data.
    pub(crate) fn contains_confirmed(&self, original: Uuid) -> rusqlite::Result<bool> {
        self.db
            .prepare_cached("SELECT 1 FROM memories WHERE db=?1 AND original=?2")?
            .exists(params![self.database.as_bytes(), original.as_bytes()])
    }

    // A lost reply may hide a successful save followed by a remote forget.
    // Keep these IDs excluded across restarts until an outcome is known.
    #[cfg(any(feature = "cli", test))]
    pub(crate) fn begin_batch(&mut self, ids: &[Uuid]) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        for id in ids {
            tx.prepare_cached("INSERT INTO in_flight VALUES (?,?)")?
                .execute(params![self.database.as_bytes(), id.as_bytes()])?;
        }
        tx.commit()
    }

    pub fn record(&mut self, originals: impl IntoIterator<Item = Uuid>) -> rusqlite::Result<()> {
        self.finish_batch(&[], originals)
    }

    pub(crate) fn finish_batch(
        &mut self,
        ids: &[Uuid],
        confirmed: impl IntoIterator<Item = Uuid>,
    ) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        for id in ids {
            tx.prepare_cached("DELETE FROM in_flight WHERE db=? AND original=?")?
                .execute(params![self.database.as_bytes(), id.as_bytes()])?;
        }
        {
            let mut insert = tx.prepare_cached("INSERT OR IGNORE INTO memories VALUES (?,?)")?;
            for id in confirmed {
                insert.execute(params![self.database.as_bytes(), id.as_bytes()])?;
            }
        }
        tx.commit()
    }

    pub fn scope(&self, local: Uuid) -> rusqlite::Result<Option<Uuid>> {
        self.db
            .query_row(
                "SELECT upstream FROM scopes WHERE db=? AND local=?",
                params![self.database.as_bytes(), local.as_bytes()],
                |row| row.get(0).map(Uuid::from_bytes),
            )
            .optional()
    }

    pub fn map_scope(&self, local: Uuid, upstream: Uuid) -> rusqlite::Result<()> {
        self.db.execute("INSERT INTO scopes VALUES (?,?,?) ON CONFLICT(db,local) DO UPDATE SET upstream=excluded.upstream",
            params![self.database.as_bytes(),local.as_bytes(),upstream.as_bytes()])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_survives_reopen_and_is_partitioned_by_database() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let database = Uuid::new_v4();
        let original = Uuid::now_v7();
        let local = Uuid::now_v7();
        let upstream = Uuid::now_v7();
        assert!(
            TransferLedger::existing(&paths, database)
                .unwrap()
                .is_none()
        );
        let mut ledger = TransferLedger::open(&paths, database).unwrap();
        assert!(!ledger.has_history().unwrap());
        ledger.record([original, original]).unwrap();
        ledger.map_scope(local, upstream).unwrap();
        drop(ledger);
        let other = TransferLedger::open(&paths, Uuid::new_v4()).unwrap();
        assert!(!other.has_history().unwrap());
        assert!(!other.contains(original).unwrap());
        assert_eq!(other.scope(local).unwrap(), None);
        let reopened = TransferLedger::open(&paths, database).unwrap();
        assert!(reopened.has_history().unwrap());
        assert!(reopened.contains(original).unwrap());
        assert_eq!(reopened.scope(local).unwrap(), Some(upstream));
    }
}
