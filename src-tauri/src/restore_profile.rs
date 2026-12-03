use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const MARKER: &str = "active-restore";

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Hồ sơ phục hồi không hợp lệ")
}

fn resolve(root: &Path, id: &str) -> io::Result<PathBuf> {
    let suffix = id.strip_prefix("restore-").ok_or_else(invalid)?;
    if suffix.len() != 32 || !suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let root = root.canonicalize()?;
    let directory = root.join(id).canonicalize()?;
    if directory.parent() != Some(root.as_path())
        || directory.file_name().and_then(|s| s.to_str()) != Some(id)
    {
        return Err(invalid());
    }
    let db = directory.join("data.sqlite3");
    if !db.symlink_metadata()?.is_file() || db.canonicalize()?.parent() != Some(directory.as_path())
    {
        return Err(invalid());
    }
    Ok(db)
}

pub(crate) fn selected(root: &Path) -> io::Result<Option<PathBuf>> {
    let marker = match fs::File::open(root.join(MARKER)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let mut id = String::new();
    marker.take(41).read_to_string(&mut id)?;
    resolve(root, &id).map(Some)
}

pub(crate) fn activate(root: &Path, id: &str) -> Result<(), Box<dyn std::error::Error>> {
    let database = resolve(root, id)?;
    let key = database.with_file_name("backup-key.dpapi");
    crate::backup_key::load(&key)?;
    let db = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let version: usize = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != crate::MIGRATIONS.len()
        || !db.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |row| {
            row.get::<_, bool>(0)
        })?
    {
        return Err(invalid().into());
    }
    crate::backup_db::verify(&db)?;
    let temp = root.join(format!(".active-{}", Uuid::new_v4().simple()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let written = file.write_all(id.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::hard_link(&temp, root.join(MARKER)));
    let _ = fs::remove_file(temp);
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selects_verified_profile_once_without_replacing_base() {
        let root = std::env::temp_dir().join(format!("ps-act-{}", Uuid::new_v4().simple()));
        fs::create_dir(&root).unwrap();
        let base = root.join("base.sqlite3");
        fs::write(&base, b"untouched").unwrap();
        let id = format!("restore-{}", Uuid::new_v4().simple());
        let stage = root.join(&id);
        fs::create_dir(&stage).unwrap();
        let db_path = stage.join("data.sqlite3");
        let mut db = Connection::open(&db_path).unwrap();
        crate::migrate(&mut db).unwrap();
        assert!(selected(&root).unwrap().is_none());
        assert!(activate(&root, "../other").is_err());
        assert!(activate(&root, &id).is_err());
        db.execute("INSERT INTO users(username,password_hash,created_at) VALUES ('fixture','fixture-hash','test')", []).unwrap();
        drop(db);
        crate::backup_key::create(&stage.join("backup-key.dpapi")).unwrap();
        activate(&root, &id).unwrap();
        assert_eq!(
            selected(&root).unwrap().unwrap(),
            db_path.canonicalize().unwrap()
        );
        assert!(activate(&root, &id).is_err());
        assert_eq!(fs::read(&base).unwrap(), b"untouched");
        for file in [
            base,
            db_path,
            root.join(MARKER),
            stage.join("backup-key.dpapi"),
        ] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(stage).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
