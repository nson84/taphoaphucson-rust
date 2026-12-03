use rusqlite::{
    backup::{Backup, StepResult},
    Connection,
};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Debug)]
pub(crate) enum SnapshotError {
    Io(io::Error),
    Sqlite(rusqlite::Error),
    Integrity,
    ForeignKeys,
    Timeout,
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::Io(_) => "Không thể ghi bản chụp SQLite",
            Self::Sqlite(_) => "Không thể sao chép SQLite",
            Self::Integrity => "Bản chụp SQLite không toàn vẹn",
            Self::ForeignKeys => "Bản chụp SQLite lỗi khóa ngoại",
            Self::Timeout => "Quá thời gian chụp SQLite",
        };
        f.write_str(message)
    }
}

impl std::error::Error for SnapshotError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for SnapshotError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for SnapshotError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        for filename in [
            "snapshot.sqlite3",
            "snapshot.sqlite3-journal",
            "snapshot.sqlite3-wal",
            "snapshot.sqlite3-shm",
        ] {
            let _ = fs::remove_file(self.0.join(filename));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

/// Produce a verified plaintext SQLite snapshot in a backend-controlled staging directory.
/// The caller must encrypt the staged file before making it available to the user.
pub(crate) fn snapshot(
    source: &Connection,
    destination: &Path,
    timeout: Duration,
) -> Result<(), SnapshotError> {
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing staging directory"))?;
    if destination.file_name().is_none() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "Missing snapshot filename").into(),
        );
    }
    let scratch_path = parent.join(format!(".sqlite-snapshot-{}", Uuid::new_v4()));
    fs::create_dir(&scratch_path)?;
    let scratch = Scratch(scratch_path);
    let staged = scratch.0.join("snapshot.sqlite3");
    {
        let mut target = Connection::open(&staged)?;
        // Keep step retries bounded by our deadline, not SQLite's default busy handler.
        target.busy_timeout(Duration::ZERO)?;
        let start = Instant::now();
        {
            let backup = Backup::new(source, &mut target)?;
            loop {
                let remaining = timeout.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    return Err(SnapshotError::Timeout);
                }
                match backup.step(128)? {
                    StepResult::Done => break,
                    StepResult::Busy | StepResult::Locked => {
                        thread::sleep(remaining.min(Duration::from_millis(10)));
                    }
                    StepResult::More => {}
                    _ => return Err(SnapshotError::Integrity),
                }
            }
        }
        let journal_mode: String =
            target.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("delete") {
            return Err(SnapshotError::Integrity);
        }
        verify(&target)?;
    }
    File::options()
        .read(true)
        .write(true)
        .open(&staged)?
        .sync_all()?;
    // Atomic and fails if destination already exists. Both paths are on the same volume.
    fs::hard_link(&staged, destination)?;
    Ok(())
}

pub(crate) fn verify(db: &Connection) -> Result<(), SnapshotError> {
    let mut integrity = db.prepare("PRAGMA integrity_check")?;
    let mut rows = integrity.query([])?;
    let Some(row) = rows.next()? else {
        return Err(SnapshotError::Integrity);
    };
    if row.get::<_, String>(0)? != "ok" || rows.next()?.is_some() {
        return Err(SnapshotError::Integrity);
    }
    let mut foreign_keys = db.prepare("PRAGMA foreign_key_check")?;
    if foreign_keys.query([])?.next()?.is_some() {
        return Err(SnapshotError::ForeignKeys);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("phuc-son-backup-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for name in [
                "source.sqlite3",
                "source.sqlite3-wal",
                "source.sqlite3-shm",
                "backup.sqlite3",
            ] {
                let _ = fs::remove_file(self.0.join(name));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn captures_committed_wal_rows_and_never_overwrites() {
        let fixture = Fixture::new();
        let source = Connection::open(fixture.0.join("source.sqlite3")).unwrap();
        source
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE ledger (amount INTEGER);
             INSERT INTO ledger (amount) VALUES (150000);",
            )
            .unwrap();
        let dest = fixture.0.join("backup.sqlite3");
        snapshot(&source, &dest, Duration::from_secs(5)).unwrap();
        source
            .execute("INSERT INTO ledger VALUES (250000)", [])
            .unwrap();
        assert!(
            matches!(snapshot(&source, &dest, Duration::from_secs(5)), Err(SnapshotError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists)
        );
        let copy =
            Connection::open_with_flags(&dest, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let amounts: i64 = copy
            .query_row("SELECT SUM(amount) FROM ledger", [], |row| row.get(0))
            .unwrap();
        assert_eq!(amounts, 150000);
        assert!(!fixture.0.read_dir().unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".sqlite-snapshot-")));
    }

    #[test]
    fn rejects_invalid_foreign_keys_without_leaving_plaintext_staging_files() {
        let fixture = Fixture::new();
        let source = Connection::open_in_memory().unwrap();
        source
            .execute_batch(
                "PRAGMA foreign_keys=OFF;
             CREATE TABLE orders (id INTEGER PRIMARY KEY);
             CREATE TABLE items (order_id INTEGER REFERENCES orders(id));
             INSERT INTO items VALUES (99);",
            )
            .unwrap();
        let dest = fixture.0.join("backup.sqlite3");
        assert!(matches!(
            snapshot(&source, &dest, Duration::from_secs(5)),
            Err(SnapshotError::ForeignKeys)
        ));
        assert_eq!(fixture.0.read_dir().unwrap().count(), 0);
    }

    #[test]
    fn expired_deadline_leaves_no_output() {
        let fixture = Fixture::new();
        let source = Connection::open_in_memory().unwrap();
        assert!(matches!(
            snapshot(&source, &fixture.0.join("backup.sqlite3"), Duration::ZERO),
            Err(SnapshotError::Timeout)
        ));
        assert_eq!(fixture.0.read_dir().unwrap().count(), 0);
    }
}
