use super::{
    LocalDirEntry, LocalFileSystem, LocalStorage, WriteSession, parse_path,
};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cap_std::ambient_authority;
use cap_std::fs::Dir;

use crate::domain::{
    AuthorizationError, ConnectStorageError, DirEntry, DirStream,
    MAX_READ_FILE_AT_RANGE_SIZE, ReadDirError, ReadFileAtError,
    StartWriteFileError, StoragePath, WriteFileSession,
};
use futures::io::{AsyncWrite, AsyncWriteExt};

const DEFAULT_LOCAL_CHUNK_SIZE: usize = 65536;

fn local_error(message: impl std::fmt::Display) -> ConnectStorageError {
    ConnectStorageError::Failed {
        kind: "local",
        message: message.to_string(),
    }
}

pub async fn connect_local(
    path: &str,
    directory: StoragePath,
) -> Result<LocalStorage, ConnectStorageError> {
    let settings = dirs::config_local_dir()
        .map(|dir| dir.join("anymount").join("local").join("bindings.json"));
    let root = connect_with_settings(path, settings.as_deref())?;
    let root = if directory.as_path().as_os_str().is_empty() {
        root
    } else {
        root.open_dir(directory.as_path()).map_err(local_error)?
    };
    Ok(LocalStorage {
        file_system: FileSystem {
            root: Ok(std::sync::Arc::new(root)),
            chunk_size: DEFAULT_LOCAL_CHUNK_SIZE,
        },
    })
}

fn connect_with_settings(
    path: &str,
    settings: Option<&Path>,
) -> Result<Dir, ConnectStorageError> {
    let parsed =
        parse_path(path).ok_or_else(|| local_error("invalid local source"))?;
    let binding = if let Some(settings) = settings {
        match std::fs::read(settings) {
            Ok(data) => {
                let bindings: std::collections::HashMap<String, PathBuf> =
                    serde_json::from_slice(&data).map_err(local_error)?;
                bindings.get(parsed.root_key).cloned()
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(local_error(error)),
        }
    } else {
        None
    };
    let parent = match binding {
        Some(parent) if parent.is_absolute() => parent,
        Some(_) => {
            return Err(local_error("local binding parent must be absolute"));
        }
        None if Path::new(parsed.root_key).is_absolute()
            && !(cfg!(unix)
                && (parsed.root_key.starts_with("\\\\")
                    || parsed.root_key.starts_with("//"))) =>
        {
            PathBuf::from(parsed.root_key)
        }
        None => {
            return Err(ConnectStorageError::MissingInput {
                kind: "local",
                input: "parent directory binding",
            });
        }
    };
    let parent = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(local_error)?;
    let root = match parsed.child_name {
        Some(child) => {
            if cfg!(windows)
                && (child.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                    || child.ends_with(['.', ' ']))
            {
                return Err(local_error("invalid child name for Windows"));
            }
            parent.open_dir(child).map_err(local_error)?
        }
        None => parent,
    };
    Ok(root)
}

#[derive(Clone)]
pub struct FileSystem {
    root: Result<std::sync::Arc<Dir>, RootOpenError>,
    chunk_size: usize,
}

#[derive(Clone, Debug)]
struct RootOpenError {
    kind: std::io::ErrorKind,
    message: String,
}

impl LocalStorage {
    /// Uses the filesystem directory at `root`.
    pub fn new(root: PathBuf) -> Self {
        Self {
            file_system: FileSystem::new(root),
        }
    }

    /// Sets the maximum chunk size used by native range reads.
    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.file_system.chunk_size = chunk_size;
        self
    }
}

impl FileSystem {
    fn new(root: PathBuf) -> Self {
        let root = Dir::open_ambient_dir(root, ambient_authority())
            .map(std::sync::Arc::new)
            .map_err(|source| RootOpenError {
                kind: source.kind(),
                message: source.to_string(),
            });
        Self {
            root,
            chunk_size: DEFAULT_LOCAL_CHUNK_SIZE,
        }
    }
}

fn root_io_error(error: &RootOpenError) -> std::io::Error {
    std::io::Error::new(error.kind, error.message.clone())
}

fn read_dir_error(source: std::io::Error) -> ReadDirError {
    if source.kind() == std::io::ErrorKind::PermissionDenied {
        ReadDirError::PermissionDenied
    } else {
        source.into()
    }
}

impl FileSystem {
    fn read_dir_entries(
        &self,
        path: StoragePath,
    ) -> Result<
        Box<
            dyn Iterator<Item = Result<Box<dyn DirEntry>, ReadDirError>> + Send,
        >,
        ReadDirError,
    > {
        let root = self.root.as_ref().map_err(root_io_error)?;
        let read_dir = if path.as_path().as_os_str().is_empty() {
            root.entries()
        } else {
            root.read_dir(path.as_path())
        };
        Ok(Box::new(read_dir.map_err(read_dir_error)?.map(|entry| {
            let entry = entry.map_err(read_dir_error)?;
            let meta = entry.metadata().map_err(read_dir_error)?;
            let accessed = meta
                .accessed()
                .map(cap_std::time::SystemTime::into_std)
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Ok(Box::new(LocalDirEntry {
                file_name: entry.file_name().to_string_lossy().into_owned(),
                is_dir: meta.is_dir(),
                size: Some(meta.len()),
                accessed: Some(accessed),
            }) as Box<dyn DirEntry>)
        })))
    }
}

impl LocalFileSystem for FileSystem {
    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        let storage = self.clone();
        let entries =
            tokio::task::spawn_blocking(move || storage.read_dir_entries(path))
                .await
                .map_err(|e| ReadDirError::Unknown {
                    message: e.to_string(),
                })??;
        Ok(Box::pin(futures::stream::unfold(
            Some(entries),
            |state| async move {
                let mut entries = state?;
                match tokio::task::spawn_blocking(move || {
                    let entry = entries.next();
                    (entry, entries)
                })
                .await
                {
                    Ok((Some(entry), entries)) => Some((entry, Some(entries))),
                    Ok((None, _)) => None,
                    Err(error) => Some((
                        Err(ReadDirError::Unknown {
                            message: error.to_string(),
                        }),
                        None,
                    )),
                }
            },
        )))
    }
    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: std::ops::Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        if range.start > range.end {
            return Err(ReadFileAtError::Unknown {
                message: "invalid range".into(),
            });
        }
        if range.is_empty() {
            return Ok(0);
        }
        let storage = self.clone();
        let file = tokio::task::spawn_blocking(move || {
            let root = storage.root.as_ref().map_err(root_io_error)?;
            let file =
                root.open(path.as_path()).map_err(ReadFileAtError::from)?;
            Ok::<_, ReadFileAtError>(std::sync::Arc::new(file.into_std()))
        })
        .await
        .map_err(|e| ReadFileAtError::Unknown {
            message: e.to_string(),
        })??;
        let mut offset = range.start;
        while offset < range.end {
            let length = (range.end - offset)
                .min(self.chunk_size.max(1).min(MAX_READ_FILE_AT_RANGE_SIZE)
                    as u64) as usize;
            let file = file.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                let mut bytes = vec![0; length];
                #[cfg(unix)]
                let count = {
                    use std::os::unix::fs::FileExt;
                    file.read_at(&mut bytes, offset)
                };
                #[cfg(windows)]
                let count = {
                    use std::os::windows::fs::FileExt;
                    file.seek_read(&mut bytes, offset)
                };
                let count = count.map_err(ReadFileAtError::from)?;
                bytes.truncate(count);
                Ok::<_, ReadFileAtError>(bytes)
            })
            .await
            .map_err(|e| ReadFileAtError::Unknown {
                message: e.to_string(),
            })??;
            if bytes.is_empty() {
                break;
            }
            writer
                .write_all(&bytes)
                .await
                .map_err(ReadFileAtError::Write)?;
            offset += bytes.len() as u64;
        }
        Ok(offset - range.start)
    }

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        let session = WriteSession::start(
            self.root.as_ref().map_err(root_io_error),
            path,
        )
        .await?;
        Ok(Box::new(session))
    }

    async fn create_directory(
        &self,
        path: StoragePath,
    ) -> Result<(), AuthorizationError> {
        let root = self
            .root
            .as_ref()
            .map_err(root_io_error)
            .map_err(picker_io_error)?
            .clone();
        tokio::task::spawn_blocking(move || root.create_dir(path.as_path()))
            .await
            .map_err(|_| AuthorizationError::Temporary)?
            .map_err(picker_io_error)
    }
}

fn picker_io_error(error: std::io::Error) -> AuthorizationError {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        AuthorizationError::PermissionDenied
    } else {
        AuthorizationError::Setup
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{AccessMode, MountConfig, Storage, StorageConfig};
    use crate::storages::ReadOnlyStorage;
    use crate::test_utils::mocks::FakeWriter;
    use crate::{read_dir, read_file_at};
    use tempfile::TempDir;

    fn storage_path(value: impl Into<PathBuf>) -> StoragePath {
        StoragePath::try_from(value.into())
            .expect("test storage path should be valid")
    }

    #[tokio::test]
    async fn picker_creates_folders_and_mounts_only_the_selected_directory() {
        let root = tempfile::tempdir().expect("temporary directory");
        std::fs::create_dir(root.path().join("projects"))
            .expect("create projects");
        std::fs::write(root.path().join("other.txt"), b"not selected")
            .expect("write sibling");
        let config: Box<dyn StorageConfig> =
            serde_json::from_value(serde_json::json!({
                "type": "local", "path": root.path(),
            }))
            .expect("local config");
        let picker =
            config.create_folder_picker("local".into()).expect("picker");
        let folders = picker.list(None).await.expect("list root");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].name, "projects");
        let folder = picker
            .create(Some(&folders[0].id), "notes")
            .await
            .expect("create folder");
        assert_eq!(
            picker
                .list(Some(&folders[0].id))
                .await
                .expect("list projects"),
            [folder.clone()]
        );
        assert!(picker.create(Some(&folders[0].id), "notes").await.is_err());
        std::fs::write(
            root.path().join("projects/notes/note.txt"),
            b"selected",
        )
        .expect("write selected file");

        let selection = picker
            .select(&folder.id, false)
            .await
            .expect("select read-only folder");
        let mount = MountConfig {
            name: "local".into(),
            path: root.path().to_path_buf(),
            read_only: true,
            storage: selection.config,
        };
        let connector = mount
            .storage
            .create_connector(mount.name.clone())
            .expect("selected folder connector");
        let storage = ReadOnlyStorage::restrict_access(
            connector.connect().await.expect("open selected folder"),
            AccessMode::new(mount.read_only),
        );
        let path = StoragePath::try_from(PathBuf::from("note.txt"))
            .expect("file path");
        let mut contents = Vec::new();
        storage
            .read_file_at(path.clone(), &mut contents, 0..64)
            .await
            .expect("read selected file");
        assert_eq!(contents, b"selected");
        assert!(matches!(
            storage.start_write_file(path).await,
            Err(StartWriteFileError::ReadOnly)
        ));
        let mut entries = storage
            .read_dir(StoragePath::root())
            .await
            .expect("list mounted root");
        use futures::TryStreamExt;
        assert_eq!(
            entries
                .try_next()
                .await
                .expect("read entry")
                .expect("note")
                .file_name(),
            "note.txt"
        );
        assert!(entries.try_next().await.expect("end of listing").is_none());
        let scoped_picker = mount.folder_picker().expect("scoped picker");
        std::fs::create_dir(root.path().join("projects/notes/nested"))
            .expect("create nested folder");
        scoped_picker
            .select("nested", false)
            .await
            .expect("select a folder within the mounted root");
        assert!(matches!(
            scoped_picker.create(None, "forbidden").await,
            Err(AuthorizationError::PermissionDenied)
        ));
        assert!(matches!(
            scoped_picker.select("nested", true).await,
            Err(AuthorizationError::PermissionDenied)
        ));
    }

    #[tokio::test]
    async fn picker_rejects_non_folder_and_traversal() {
        let root = tempfile::tempdir().expect("temporary directory");
        std::fs::write(root.path().join("file"), b"not a folder")
            .expect("write file");
        let config: Box<dyn StorageConfig> =
            serde_json::from_value(serde_json::json!({
                "type": "local", "path": root.path(),
            }))
            .expect("local config");
        let picker =
            config.create_folder_picker("local".into()).expect("picker");
        for id in [
            "file",
            "../outside",
            "a/../outside",
            "a\\..\\outside",
            "/outside",
        ] {
            assert!(matches!(
                picker.select(id, true).await,
                Err(AuthorizationError::Setup)
            ));
        }
        assert!(matches!(
            picker.create(None, "../outside").await,
            Err(AuthorizationError::Setup)
        ));
    }

    #[test]
    fn local_config_round_trips() {
        let dir = TempDir::new().expect("temporary directory");
        let child = dir.path().join("notes");
        std::fs::create_dir(&child).expect("create child");
        let config: Box<dyn StorageConfig> = serde_json::from_value(
            serde_json::json!({"type": "local", "path": child}),
        )
        .expect("deserialize local config");
        let serialized =
            serde_json::to_value(&config).expect("serialize local config");
        assert_eq!(serialized["type"], "local");
        let restored: Box<dyn StorageConfig> =
            serde_json::from_value(serialized.clone())
                .expect("restore local config");
        assert_eq!(
            serde_json::to_value(restored).expect("serialize restored config"),
            serialized
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_child_cannot_escape_through_symlink() {
        let dir = TempDir::new().expect("temporary directory");
        let parent = dir.path().join("parent");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&parent).expect("create parent");
        std::fs::create_dir(&outside).expect("create outside directory");
        std::os::unix::fs::symlink(&outside, parent.join("notes"))
            .expect("create symlink");
        let source = parent.join("notes");
        assert!(
            connect_with_settings(source.to_str().expect("UTF-8 path"), None)
                .is_err()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn local_bindings_resolve_child_and_reject_missing_inputs() {
        let dir = TempDir::new().expect("temporary directory");
        let parent = dir.path().join("parent");
        std::fs::create_dir_all(parent.join("notes")).expect("create child");
        std::fs::write(parent.join("notes").join("example"), b"content")
            .expect("write file");
        let settings = dir.path().join("bindings.json");
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let source = format!("root:{id}/notes");
        assert!(matches!(
            connect_with_settings(&source, Some(&settings)),
            Err(ConnectStorageError::MissingInput { .. })
        ));
        std::fs::write(
            &settings,
            serde_json::to_vec(
                &serde_json::json!({(id): &parent, "/foreign": &parent}),
            )
            .expect("json"),
        )
        .expect("write bindings");
        let root = connect_with_settings(&source, Some(&settings))
            .expect("connect bound child");
        assert!(root.is_file("example"));
        assert!(
            connect_with_settings(
                &format!("root:{id}/missing"),
                Some(&settings)
            )
            .is_err()
        );
        assert!(
            connect_with_settings(&format!("root:{id}/.."), Some(&settings))
                .is_err()
        );
        assert!(
            connect_with_settings("relative/notes", Some(&settings)).is_err()
        );
        assert!(
            connect_with_settings("/foreign/notes", Some(&settings)).is_ok()
        );
        assert!(connect_with_settings(&source, Some(&settings)).is_ok());

        let absolute = parent.join("notes");
        let absolute = absolute.to_str().expect("UTF-8 path");
        assert!(connect_with_settings(absolute, None).is_ok());
        assert!(
            connect_with_settings(
                parent.join("missing").to_str().expect("UTF-8 path"),
                None
            )
            .is_err()
        );
        std::fs::write(&settings, b"{").expect("write invalid settings");
        assert!(connect_with_settings(absolute, Some(&settings)).is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn async_storage_lists_and_reads_ranges() {
        let dir = TempDir::new().expect("temporary directory");
        std::fs::write(dir.path().join("note"), [0, 1, 254, 255])
            .expect("write");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let entries = Storage::read_dir(&storage, StoragePath::root())
            .await
            .expect("list");
        let entries: Vec<_> = futures::TryStreamExt::try_collect(entries)
            .await
            .expect("entries");
        let entry = entries
            .iter()
            .find(|entry| entry.file_name() == "note")
            .expect("entry");
        assert_eq!(entry.size(), Some(4));
        assert!(entry.accessed().is_some());
        let path = storage_path("note");
        let mut writer = FakeWriter::new();
        let count =
            Storage::read_file_at(&storage, path.clone(), &mut writer, 1..3)
                .await
                .expect("range");
        assert_eq!(count, 2);
        assert_eq!(writer.flat_bytes(), [1, 254]);
        let mut writer = FakeWriter::new();
        assert_eq!(
            Storage::read_file_at(&storage, path.clone(), &mut writer, 3..7)
                .await
                .expect("short range"),
            1
        );
        assert_eq!(writer.flat_bytes(), [255]);
        assert_eq!(
            Storage::read_file_at(&storage, path.clone(), &mut writer, 4..5)
                .await
                .expect("EOF"),
            0
        );
        assert!(
            Storage::read_file_at(&storage, path, &mut writer, 2..1)
                .await
                .is_err()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn range_reads_await_partial_pending_writes_without_seeking_sink() {
        let dir = TempDir::new().expect("temporary directory");
        std::fs::write(dir.path().join("file"), [0, 1, 2, 3, 4, 5])
            .expect("write");
        let storage =
            LocalStorage::new(dir.path().to_path_buf()).with_chunk_size(3);
        let mut writer = FakeWriter::new();
        writer.bytes.push(9);
        writer.max_write = 1;
        writer.pending = true;
        let count = storage
            .read_file_at(storage_path("file"), &mut writer, 2..6)
            .await
            .expect("range");
        assert_eq!(count, 4);
        assert_eq!(writer.bytes, [9, 2, 3, 4, 5]);
        assert_eq!(writer.pending_polls, 4);
        assert_eq!((writer.flushes, writer.closes), (0, 0));

        let mut cursor = futures::io::Cursor::new(vec![9; 6]);
        cursor.set_position(1);
        crate::read_file_at(&storage, PathBuf::from("file"), &mut cursor, 2..5)
            .await
            .expect("read at sink cursor");
        assert_eq!(cursor.position(), 4);
        assert_eq!(cursor.into_inner(), [9, 2, 3, 4, 9, 9]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn range_reads_preserve_sink_errors_and_reject_zero_writes() {
        let dir = TempDir::new().expect("temporary directory");
        std::fs::write(dir.path().join("file"), [0, 1, 2, 3, 4, 5])
            .expect("write");
        let storage =
            LocalStorage::new(dir.path().to_path_buf()).with_chunk_size(3);
        for zero in [false, true] {
            let mut writer = FakeWriter::new();
            writer.max_write = 1;
            writer.pending = true;
            if zero {
                writer.zero_after = Some(2);
            } else {
                writer.fail_after = Some(2);
            }
            let error = crate::read_file_at(
                &storage,
                PathBuf::from("file"),
                &mut writer,
                1..6,
            )
            .await
            .expect_err("sink must fail");
            let ReadFileAtError::Write(source) = error else {
                panic!("expected sink error, got {error:?}");
            };
            assert_eq!(
                source.kind(),
                if zero {
                    std::io::ErrorKind::WriteZero
                } else {
                    std::io::ErrorKind::PermissionDenied
                }
            );
            if !zero {
                assert_eq!(source.to_string(), "test sink failure");
            }
            assert_eq!(writer.bytes, [1, 2]);
            assert_eq!((writer.flushes, writer.closes), (0, 0));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ranges_compose_with_non_send_sessions_without_finalizing() {
        use crate::test_utils::mocks::{MemoryWriteStorage, WriteSessionState};
        use futures::io::AsyncWriteExt;
        use std::{cell::RefCell, rc::Rc};

        let dir = TempDir::new().expect("temporary directory");
        std::fs::write(dir.path().join("file"), [0, 1, 2, 3, 4, 5])
            .expect("write");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        for short in [false, true] {
            let state = Rc::new(RefCell::new(WriteSessionState::default()));
            let destination = MemoryWriteStorage(&state);
            let mut session = destination
                .start_write_file(storage_path("copy"))
                .await
                .expect("start");
            session.write_all(&[9]).await.expect("prefix");
            let result = crate::read_file_at(
                &storage,
                PathBuf::from("file"),
                session.as_mut(),
                2..if short { 8 } else { 6 },
            )
            .await;
            if short {
                assert!(matches!(
                    result,
                    Err(ReadFileAtError::RangeNotSatisfiable)
                ));
            } else {
                result.expect("copy range");
            }
            assert_eq!(state.borrow().staged, [9, 2, 3, 4, 5]);
            assert!(state.borrow().committed.is_none());
            assert!(
                state.borrow().events.iter().all(|event| *event == "write")
            );
            session.write_all(&[8]).await.expect("sink stays open");
            if short {
                session.abort().await.expect("caller abort");
                assert!(state.borrow().committed.is_none());
                assert!(state.borrow().staged.is_empty());
            } else {
                session.finish().await.expect("caller commit");
                assert_eq!(
                    state.borrow().committed.as_deref(),
                    Some([9, 2, 3, 4, 5, 8].as_slice())
                );
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn large_sparse_reads_are_chunked_and_writer_errors_stop_reads() {
        let dir = TempDir::new().expect("temporary directory");
        let start = 1_u64 << 40;
        let _file = crate::test_utils::create_sparse_file(
            &dir.path().join("sparse"),
            start + 131_073,
        )
        .expect("create sparse file");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let path = storage_path("sparse");
        let mut writer = crate::test_utils::mocks::CountingWriter::new();
        let count = Storage::read_file_at(
            &storage,
            path.clone(),
            &mut writer,
            start..start + 131_073,
        )
        .await
        .expect("read sparse range");
        assert_eq!(count, 131_073);
        assert_eq!(writer.total, count);
        assert!(writer.max_chunk <= MAX_READ_FILE_AT_RANGE_SIZE);
        assert_eq!(writer.calls, 3);
        let mut writer = crate::test_utils::mocks::CountingWriter::new();
        writer.fail_after = Some(2);
        let result =
            Storage::read_file_at(&storage, path, &mut writer, 0..start).await;
        assert!(matches!(result, Err(ReadFileAtError::Write(_))));
        assert_eq!(writer.calls, 2);
        assert_eq!(writer.total, 2 * MAX_READ_FILE_AT_RANGE_SIZE as u64);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn async_listing_preserves_missing_and_wrong_type_errors() {
        let dir = TempDir::new().expect("temporary directory");
        std::fs::write(dir.path().join("file"), b"data").expect("write file");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        assert!(matches!(
            Storage::read_dir(&storage, storage_path("missing")).await,
            Err(ReadDirError::NotFound)
        ));
        assert!(matches!(
            Storage::read_dir(&storage, storage_path("file")).await,
            Err(ReadDirError::NotADirectory)
        ));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn async_range_does_not_follow_symlinks_outside_root() {
        use std::os::unix::fs::symlink;
        let root = TempDir::new().expect("root");
        let outside = TempDir::new().expect("outside");
        std::fs::write(outside.path().join("secret"), b"secret")
            .expect("write");
        symlink(outside.path().join("secret"), root.path().join("link"))
            .expect("symlink");
        let storage = LocalStorage::new(root.path().to_path_buf());
        assert!(
            Storage::read_file_at(
                &storage,
                storage_path("link"),
                &mut FakeWriter::new(),
                0..6
            )
            .await
            .is_err()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn writes_create_nested_files_and_replace_shorter_or_empty() {
        let dir = TempDir::new().expect("temporary directory");
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).expect("nested directory");
        let file = nested.join("note");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let path = storage_path("nested/note");

        let mut session =
            storage.start_write_file(path.clone()).await.expect("start");
        session
            .write_all(b"original")
            .await
            .expect("stage contents");
        assert_eq!(
            std::fs::metadata(&file)
                .expect_err("not yet published")
                .kind(),
            std::io::ErrorKind::NotFound,
        );
        session.finish().await.expect("publish");
        assert_eq!(std::fs::read(&file).expect("read new file"), b"original");

        let mut session =
            storage.start_write_file(path.clone()).await.expect("start");
        session.write_all(b"new").await.expect("stage replacement");
        session.flush().await.expect("flush");
        assert_eq!(
            std::fs::read(&file).expect("read after flush"),
            b"original"
        );
        session.close().await.expect("close");
        assert_eq!(
            std::fs::read(&file).expect("read after close"),
            b"original"
        );
        assert!(session.write_all(b"extra").await.is_err());
        session.finish().await.expect("publish after close");
        assert_eq!(std::fs::read(&file).expect("read replacement"), b"new");

        let mut empty = storage.start_write_file(path).await.expect("start");
        empty.finish().await.expect("publish empty replacement");
        assert!(
            std::fs::read(&file)
                .expect("read empty replacement")
                .is_empty()
        );

        session.finish().await.expect("finish is idempotent");
        assert!(
            std::fs::read(&file)
                .expect("read after repeated finish")
                .is_empty()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn canceled_finish_resumes_the_original_commit() {
        use futures::FutureExt;

        let dir = TempDir::new().expect("temporary directory");
        let file = dir.path().join("note");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let mut session = storage
            .start_write_file(storage_path("note"))
            .await
            .expect("start");

        session.write_all(b"new").await.expect("stage contents");
        session.close().await.expect("seal input");
        assert!(session.finish().now_or_never().is_none());
        assert!(session.abort().await.is_err());
        session.finish().await.expect("resume original finish");
        assert_eq!(std::fs::read(file).expect("committed file"), b"new");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn writes_stream_more_than_one_mib() {
        let dir = TempDir::new().expect("temporary directory");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let mut session = storage
            .start_write_file(storage_path("large"))
            .await
            .expect("start");

        const CHUNK_SIZE: usize = 512 * 1024;
        let mut chunk = vec![0; CHUNK_SIZE];
        for byte in [1, 2, 3] {
            chunk.fill(byte);
            session.write_all(&chunk).await.expect("write chunk");
        }
        session.finish().await.expect("publish");
        let output =
            std::fs::read(dir.path().join("large")).expect("read large file");
        assert_eq!(output.len(), 3 * CHUNK_SIZE);
        for (chunk, byte) in output.chunks_exact(CHUNK_SIZE).zip([1, 2, 3]) {
            assert!(chunk.iter().all(|&value| value == byte));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn abort_and_drop_preserve_existing_file() {
        use futures::FutureExt;

        let dir = TempDir::new().expect("temporary directory");
        let file = dir.path().join("note");
        std::fs::write(&file, b"old").expect("write old file");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let path = storage_path("note");

        let mut session =
            storage.start_write_file(path.clone()).await.expect("start");
        session.write_all(b"aborted").await.expect("write");
        assert!(session.abort().now_or_never().is_none());
        assert!(session.finish().await.is_err());
        session.abort().await.expect("resume cleanup");
        session.abort().await.expect("abort is idempotent");
        assert_eq!(std::fs::read(&file).expect("read after abort"), b"old");
        let entries = std::fs::read_dir(dir.path())
            .expect("list after abort")
            .collect::<Result<Vec<_>, _>>()
            .expect("entries after abort");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path(), file);

        let mut session = storage.start_write_file(path).await.expect("start");
        session.write_all(b"dropped").await.expect("write");
        drop(session);
        assert_eq!(std::fs::read(&file).expect("read after drop"), b"old");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn write_start_reports_invalid_root_parent_and_target() {
        let dir = TempDir::new().expect("temporary directory");
        std::fs::write(dir.path().join("file"), b"data").expect("write file");
        std::fs::create_dir(dir.path().join("directory"))
            .expect("create directory");
        let missing_root = LocalStorage::new(dir.path().join("missing-root"));
        let storage = LocalStorage::new(dir.path().to_path_buf());

        assert!(matches!(
            missing_root.start_write_file(storage_path("note")).await,
            Err(StartWriteFileError::NotFound)
        ));
        assert!(matches!(
            storage.start_write_file(storage_path("file/note")).await,
            Err(StartWriteFileError::NotADirectory)
        ));
        assert!(matches!(
            storage.start_write_file(storage_path("missing/note")).await,
            Err(StartWriteFileError::NotFound)
        ));
        assert!(matches!(
            storage.start_write_file(storage_path("directory")).await,
            Err(StartWriteFileError::NotAFile)
        ));
        assert!(matches!(
            storage.start_write_file(StoragePath::root()).await,
            Err(StartWriteFileError::NotAFile)
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn finish_fails_if_staged_target_becomes_a_directory() {
        let dir = TempDir::new().expect("temporary directory");
        let target = dir.path().join("note");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let mut session = storage
            .start_write_file(storage_path("note"))
            .await
            .expect("start");
        session.write_all(b"staged").await.expect("write");
        std::fs::create_dir(&target).expect("create directory at target");
        let marker = target.join("marker");
        std::fs::write(&marker, b"keep").expect("write directory marker");

        assert!(session.finish().await.is_err());
        drop(session);
        assert_eq!(
            std::fs::read(marker).expect("directory marker survives"),
            b"keep"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn writes_reject_symlinks_outside_root() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().expect("storage root");
        let outside = TempDir::new().expect("outside directory");
        let secret = outside.path().join("secret");
        std::fs::write(&secret, b"secret").expect("write outside file");
        let file_link = root.path().join("outside-file");
        symlink(&secret, &file_link).expect("file symlink");
        symlink(outside.path(), root.path().join("outside-dir"))
            .expect("directory symlink");
        let storage = LocalStorage::new(root.path().to_path_buf());

        for path in ["outside-dir/secret", "outside-file"] {
            assert!(matches!(
                storage.start_write_file(storage_path(path)).await,
                Err(StartWriteFileError::PermissionDenied)
            ));
        }
        assert_eq!(
            std::fs::read_link(file_link).expect("file symlink survives"),
            secret
        );
        assert_eq!(
            std::fs::read(secret).expect("outside file survives"),
            b"secret"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn finish_rejects_a_directory_replaced_after_staging() {
        let root = TempDir::new().expect("storage root");
        let parent = root.path().join("notes");
        let moved = root.path().join("moved");
        std::fs::create_dir(&parent).expect("target directory");
        let storage = LocalStorage::new(root.path().to_path_buf());
        let mut session = storage
            .start_write_file(storage_path("notes/note"))
            .await
            .expect("start");
        session.write_all(b"staged").await.expect("write");

        std::fs::rename(&parent, &moved).expect("move directory");
        std::fs::create_dir(&parent).expect("replace directory");
        assert!(matches!(
            session.finish().await,
            Err(crate::WriteFileError::PermissionDenied)
        ));
        assert!(!parent.join("note").exists());
        assert!(!moved.join("note").exists());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn replacement_preserves_unix_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("temporary directory");
        let file = dir.path().join("note");
        std::fs::write(&file, b"old").expect("write old file");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o751))
            .expect("set mode");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let mut session = storage
            .start_write_file(storage_path("note"))
            .await
            .expect("start");
        session.write_all(b"new").await.expect("write");
        session.finish().await.expect("publish");

        assert_eq!(std::fs::read(&file).expect("read replacement"), b"new");
        let permissions =
            std::fs::metadata(&file).expect("read mode").permissions();
        assert_eq!(permissions.mode() & 0o777, 0o751);

        std::fs::set_permissions(
            &file,
            std::fs::Permissions::from_mode(0o4751),
        )
        .expect("set privileged mode");
        let mut session = storage
            .start_write_file(storage_path("note"))
            .await
            .expect("start");
        session
            .write_all(b"do not replace")
            .await
            .expect("stage contents");
        assert!(matches!(
            session.finish().await,
            Err(crate::WriteFileError::PermissionDenied)
        ));
        assert_eq!(
            std::fs::read(&file).expect("privileged file unchanged"),
            b"new"
        );
    }

    #[test]
    fn new_and_with_chunk_size() {
        let storage =
            LocalStorage::new(PathBuf::from("/tmp")).with_chunk_size(4096);
        let _ = storage;
    }

    #[test]
    fn read_dir_returns_entries() {
        let dir =
            TempDir::new().expect("temporary directory should be created");
        let path = dir.path();
        let file_path = path.join("f.txt");
        let content = b"hello world";
        std::fs::write(&file_path, content)
            .expect("test file should be written");
        let subdir = path.join("sub");
        std::fs::create_dir(&subdir)
            .expect("test subdirectory should be created");

        let storage = LocalStorage::new(path.to_path_buf());
        let iter = storage
            .file_system
            .read_dir_entries(StoragePath::root())
            .expect("test directory should be readable");
        let entries: Vec<_> = iter.collect::<Result<_, _>>().expect("entries");
        assert!(entries.len() >= 2);

        let file_entry = entries
            .iter()
            .find(|e| e.file_name() == "f.txt")
            .expect("test file entry should exist");
        assert_eq!(file_entry.file_name(), "f.txt");
        assert!(!file_entry.is_dir());
        assert_eq!(file_entry.size(), Some(content.len() as u64));

        let dir_entry = entries
            .iter()
            .find(|e| e.file_name() == "sub")
            .expect("test directory entry should exist");
        assert!(dir_entry.is_dir());
    }

    #[test]
    fn read_dir_allows_nested_directory() {
        let dir =
            TempDir::new().expect("temporary directory should be created");
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested)
            .expect("nested directory should be created");
        std::fs::write(nested.join("f.txt"), b"nested")
            .expect("nested test file should be written");

        let storage = LocalStorage::new(dir.path().to_path_buf());
        let entries: Vec<_> = storage
            .file_system
            .read_dir_entries(storage_path("nested"))
            .expect("nested directory should be readable")
            .collect::<Result<_, _>>()
            .expect("entries");

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].file_name(), "f.txt");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn read_dir_rejects_absolute_path() {
        let dir =
            TempDir::new().expect("temporary directory should be created");
        let storage = LocalStorage::new(dir.path().to_path_buf());

        let result = read_dir(&storage, dir.path().to_path_buf()).await;

        assert!(matches!(result, Err(crate::ReadDirError::InvalidPath(_))));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn read_dir_rejects_parent_components() {
        let dir =
            TempDir::new().expect("temporary directory should be created");
        let storage = LocalStorage::new(dir.path().to_path_buf());

        let parent = read_dir(&storage, PathBuf::from("..")).await;
        let nested =
            read_dir(&storage, PathBuf::from("nested/../../outside")).await;

        assert!(matches!(parent, Err(crate::ReadDirError::InvalidPath(_))));
        assert!(matches!(nested, Err(crate::ReadDirError::InvalidPath(_))));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn read_file_at_writes_exact_range() {
        let dir =
            TempDir::new().expect("temporary directory should be created");
        let path = dir.path();
        let body: Vec<u8> = (0..5000).map(|i| (i % 256) as u8).collect();
        let file_path = path.join("f");
        std::fs::write(&file_path, &body).expect("test file should be written");

        let storage = LocalStorage::new(path.to_path_buf());
        let mut writer = FakeWriter::new();
        storage
            .read_file_at(storage_path("f"), &mut writer, 0..5000)
            .await
            .expect("test range should be readable");
        assert_eq!(writer.total_bytes(), 5000);
        assert_eq!(writer.flat_bytes(), body);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn read_file_at_allows_nested_file() {
        let dir =
            TempDir::new().expect("temporary directory should be created");
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested)
            .expect("nested directory should be created");
        std::fs::write(nested.join("f.txt"), b"nested")
            .expect("nested test file should be written");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let mut writer = FakeWriter::new();

        storage
            .read_file_at(storage_path("nested/f.txt"), &mut writer, 0..6)
            .await
            .expect("nested file should be readable");

        assert_eq!(writer.flat_bytes(), b"nested");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn read_file_at_rejects_absolute_path() {
        let dir =
            TempDir::new().expect("temporary directory should be created");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let mut writer = FakeWriter::new();

        let result = read_file_at(
            &storage,
            dir.path().join("outside"),
            &mut writer,
            0..1,
        )
        .await;

        assert!(matches!(
            result,
            Err(crate::ReadFileAtError::InvalidPath(_))
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn read_file_at_rejects_parent_components() {
        let dir =
            TempDir::new().expect("temporary directory should be created");
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let mut writer = FakeWriter::new();

        let parent = read_file_at(
            &storage,
            PathBuf::from("../outside"),
            &mut writer,
            0..1,
        )
        .await;
        let nested = read_file_at(
            &storage,
            PathBuf::from("nested/../../outside"),
            &mut writer,
            0..1,
        )
        .await;

        assert!(matches!(
            parent,
            Err(crate::ReadFileAtError::InvalidPath(_))
        ));
        assert!(matches!(
            nested,
            Err(crate::ReadFileAtError::InvalidPath(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn operations_reject_symlinks_outside_root() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().expect("storage root should be created");
        let outside =
            TempDir::new().expect("outside directory should be created");
        std::fs::write(outside.path().join("secret"), b"secret")
            .expect("outside test file should be written");
        symlink(outside.path(), root.path().join("outside-dir"))
            .expect("outside directory symlink should be created");
        symlink(
            outside.path().join("secret"),
            root.path().join("outside-file"),
        )
        .expect("outside file symlink should be created");
        let storage = LocalStorage::new(root.path().to_path_buf());
        let mut writer = FakeWriter::new();

        let directory = storage
            .file_system
            .read_dir_entries(storage_path("outside-dir"));
        let file = storage
            .read_file_at(storage_path("outside-file"), &mut writer, 0..6)
            .await;

        assert!(matches!(directory, Err(ReadDirError::PermissionDenied)));
        assert!(matches!(file, Err(ReadFileAtError::PermissionDenied)));
        assert_eq!(writer.total_bytes(), 0);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn operations_allow_symlinks_inside_root() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().expect("storage root should be created");
        let nested = root.path().join("nested");
        std::fs::create_dir(&nested)
            .expect("nested directory should be created");
        std::fs::write(nested.join("f.txt"), b"inside")
            .expect("nested test file should be written");
        symlink("nested", root.path().join("internal-dir"))
            .expect("internal directory symlink should be created");
        symlink("nested/f.txt", root.path().join("internal-file"))
            .expect("internal file symlink should be created");
        let storage = LocalStorage::new(root.path().to_path_buf());
        let mut writer = FakeWriter::new();

        let entries: Vec<_> = storage
            .file_system
            .read_dir_entries(storage_path("internal-dir"))
            .expect("internal directory symlink should be readable")
            .collect::<Result<_, _>>()
            .expect("entries");
        storage
            .read_file_at(storage_path("internal-file"), &mut writer, 0..6)
            .await
            .expect("internal file symlink should be readable");

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].file_name(), "f.txt");
        assert_eq!(writer.flat_bytes(), b"inside");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn read_file_at_caps_at_range() {
        let dir =
            TempDir::new().expect("temporary directory should be created");
        let path = dir.path();
        let body: Vec<u8> = (0..10_000).map(|i| (i % 256) as u8).collect();
        let file_path = path.join("f");
        std::fs::write(&file_path, &body).expect("test file should be written");

        let storage = LocalStorage::new(path.to_path_buf());
        let mut writer = FakeWriter::new();
        storage
            .read_file_at(storage_path("f"), &mut writer, 0..5000)
            .await
            .expect("test range should be readable");
        assert_eq!(writer.total_bytes(), 5000);
    }
}
