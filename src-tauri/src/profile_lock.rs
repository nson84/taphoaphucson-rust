use std::{
    fs::{File, OpenOptions},
    io,
    path::Path,
};

/// Keep the lock open for the full app lifetime, including before opening SQLite.
pub(crate) struct ProfileLock {
    _file: File,
}

impl ProfileLock {
    pub(crate) fn acquire(root: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("phuc-son.lock"))?;
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                "Hồ sơ Phúc Sơn đang mở ở cửa sổ khác",
            ),
            std::fs::TryLockError::Error(source) => source,
        })?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn one_owner_per_profile_and_reopens_after_release() {
        let root = std::env::temp_dir().join(format!("ps-lock-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&root).unwrap();
        let first = ProfileLock::acquire(&root).unwrap();
        assert!(
            matches!(ProfileLock::acquire(&root), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
        drop(first);
        drop(ProfileLock::acquire(&root).unwrap());
        fs::remove_file(root.join("phuc-son.lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
