use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

use super::config_file::{open_lock, validate_lock};

pub fn transaction(target: &Path) -> io::Result<File> {
    let file = sidecar(target, ".anymount.transaction.lock")?;
    file.lock()?;
    Ok(file)
}

pub fn owner(target: &Path) -> io::Result<File> {
    let file = sidecar(target, ".anymount.owner.lock")?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => {
            io::Error::from(io::ErrorKind::WouldBlock)
        }
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}

fn sidecar(target: &Path, suffix: &str) -> io::Result<File> {
    let mut name = target.as_os_str().to_os_string();
    name.push(suffix);
    open_lock(&PathBuf::from(name))
}

pub type FileId = (u64, u64);

pub fn stamp(lock: &mut File) -> io::Result<Option<(FileId, FileId)>> {
    lock.rewind()?;
    let mut bytes = Vec::new();
    lock.take(257).read_to_end(&mut bytes)?;
    if bytes.len() > 256 {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&bytes).ok())
}

pub fn anchor(lock: &mut File, identity: FileId) -> io::Result<FileId> {
    Ok(match stamp(lock)? {
        Some((anchor, latest)) if latest == identity => anchor,
        _ => identity,
    })
}

pub fn record(
    lock: &mut File,
    anchor: FileId,
    latest: FileId,
) -> io::Result<()> {
    validate_lock(lock)?;
    let bytes =
        serde_json::to_vec(&(anchor, latest)).map_err(io::Error::other)?;
    lock.rewind()?;
    lock.write_all(&bytes)?;
    lock.set_len(bytes.len() as u64)?;
    lock.sync_all()
}

#[cfg(test)]
mod tests {
    use super::super::tests::create_file_symlink;
    use super::*;

    #[test]
    fn transaction_rejects_directory_lock() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let target = directory.path().join("config.json");
        std::fs::create_dir(
            directory
                .path()
                .join("config.json.anymount.transaction.lock"),
        )
        .expect("create lock directory");

        assert!(transaction(&target).is_err());
    }

    #[test]
    fn transaction_rejects_hard_linked_lock() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let target = directory.path().join("config.json");
        let other = directory.path().join("other");
        std::fs::write(&other, "unchanged").expect("write other");
        std::fs::hard_link(
            &other,
            directory
                .path()
                .join("config.json.anymount.transaction.lock"),
        )
        .expect("hard link");

        assert!(transaction(&target).is_err());
        assert_eq!(std::fs::read_to_string(other).expect("read"), "unchanged");
    }

    #[test]
    fn transaction_rejects_symlink_lock() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let target = directory.path().join("config.json");
        let other = directory.path().join("other");
        std::fs::write(&other, "unchanged").expect("write other file");
        create_file_symlink(
            &other,
            &directory
                .path()
                .join("config.json.anymount.transaction.lock"),
        );

        assert!(transaction(&target).is_err());
        assert_eq!(
            std::fs::read_to_string(other).expect("read other file"),
            "unchanged"
        );
    }
}
