use super::{
    LocalFileSystem, LocalStorage, LocalStorageConfig, folder_component,
    folder_path,
};
use crate::domain::{
    AuthorizationError, FolderPicker, FolderSelection, ReadDirError, Storage,
    StorageFolder, StoragePath,
};
use futures::TryStreamExt;

impl LocalStorageConfig {
    async fn open_for_picker(
        &self,
    ) -> Result<LocalStorage, AuthorizationError> {
        self.open().await.map_err(|_| AuthorizationError::Setup)
    }

    fn require_writable(&self) -> Result<(), AuthorizationError> {
        if self.read_only {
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
impl FolderPicker for LocalStorageConfig {
    async fn list(
        &self,
        parent: Option<&str>,
    ) -> Result<Vec<StorageFolder>, AuthorizationError> {
        let path = parent
            .map(folder_path)
            .transpose()?
            .unwrap_or_else(StoragePath::root);
        let storage = self.open_for_picker().await?;
        let mut entries =
            storage.read_dir(path).await.map_err(picker_read_error)?;
        let mut folders = Vec::new();
        while let Some(entry) =
            entries.try_next().await.map_err(picker_read_error)?
        {
            if !entry.is_dir() {
                continue;
            }

            let name = entry.file_name();
            if folder_component(&name) {
                folders.push(StorageFolder {
                    id: join_folder(parent, &name),
                    name,
                });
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
        self.open_for_picker()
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
        let storage = self.open_for_picker().await?;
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
        let mut config = self.clone();
        config.directory =
            Some(join_folder(config.directory.as_deref(), folder_id));
        config.read_only = !writable;
        Ok(FolderSelection {
            config: Box::new(config),
            permission_id: None,
        })
    }
}
