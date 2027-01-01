use super::{
    LocalFileSystem, LocalStorage, LocalStorageConfig, folder_component,
    folder_path,
};
use crate::domain::{
    AuthorizationError, FolderPicker, FolderSelection, ReadDirError, Storage,
    StorageFolder, StoragePath,
};
use futures::TryStreamExt;

pub struct LocalFolderPicker {
    config: LocalStorageConfig,
}

impl LocalFolderPicker {
    pub fn new(config: LocalStorageConfig) -> Self {
        Self { config }
    }

    async fn storage(&self) -> Result<LocalStorage, AuthorizationError> {
        self.config
            .open()
            .await
            .map_err(|_| AuthorizationError::Setup)
    }

    fn require_writable(&self) -> Result<(), AuthorizationError> {
        if self.config.read_only {
            return Err(AuthorizationError::PermissionDenied);
        }
        Ok(())
    }
}

fn join_folder(parent: Option<&str>, child: &str) -> String {
    match parent {
        Some(parent) => format!("{parent}/{child}"),
        None => child.into(),
    }
}

fn picker_read_error(error: ReadDirError) -> AuthorizationError {
    match error {
        ReadDirError::Authorization(error) => error,
        ReadDirError::PermissionDenied => AuthorizationError::PermissionDenied,
        _ => AuthorizationError::Setup,
    }
}

#[async_trait::async_trait(?Send)]
impl FolderPicker for LocalFolderPicker {
    async fn list(
        &self,
        parent: Option<&str>,
    ) -> Result<Vec<StorageFolder>, AuthorizationError> {
        let path = parent
            .map(folder_path)
            .transpose()?
            .unwrap_or_else(StoragePath::root);
        let storage = self.storage().await?;
        let mut entries =
            storage.read_dir(path).await.map_err(picker_read_error)?;
        let mut folders = Vec::new();
        while let Some(entry) =
            entries.try_next().await.map_err(picker_read_error)?
        {
            if entry.is_dir() {
                let name = entry.file_name();
                if folder_component(&name) {
                    folders.push(StorageFolder {
                        id: join_folder(parent, &name),
                        name,
                    });
                }
            }
        }
        Ok(folders)
    }

    async fn create(
        &self,
        parent: Option<&str>,
        name: &str,
    ) -> Result<StorageFolder, AuthorizationError> {
        self.require_writable()?;
        if !folder_component(name) {
            return Err(AuthorizationError::Setup);
        }
        let id = join_folder(parent, name);
        let path = folder_path(&id)?;
        self.storage()
            .await?
            .file_system
            .create_directory(path)
            .await?;
        Ok(StorageFolder {
            id,
            name: name.into(),
        })
    }

    async fn select(
        &self,
        folder_id: &str,
        writable: bool,
    ) -> Result<FolderSelection, AuthorizationError> {
        if writable {
            self.require_writable()?;
        }
        let path = folder_path(folder_id)?;
        let storage = self.storage().await?;
        drop(storage.read_dir(path).await.map_err(picker_read_error)?);
        if writable
            && let Some(access) = storage.access()
            && !access
                .check(false)
                .await
                .map_err(|_| AuthorizationError::PermissionDenied)?
        {
            return Err(AuthorizationError::PermissionDenied);
        }
        let mut config = self.config.clone();
        config.directory =
            Some(join_folder(config.directory.as_deref(), folder_id));
        config.read_only = !writable;
        Ok(FolderSelection {
            config: Box::new(config),
            permission_id: None,
        })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use crate::domain::{
        AuthorizationError, StartWriteFileError, StorageConfig, StoragePath,
    };
    use std::path::PathBuf;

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
        let picker = config
            .create_folder_picker("local".into())
            .expect("picker")
            .expect("supported");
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
        let connector = selection
            .config
            .create_connector("local".into())
            .expect("selected folder connector");
        let storage = connector.connect().await.expect("open selected folder");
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
            Err(StartWriteFileError::PermissionDenied)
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
        let scoped_picker = selection
            .config
            .create_folder_picker("read-only".into())
            .expect("scoped picker")
            .expect("supported");
        assert!(matches!(
            scoped_picker.create(None, "forbidden").await,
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
        let picker = config
            .create_folder_picker("local".into())
            .expect("picker")
            .expect("supported");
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
}
