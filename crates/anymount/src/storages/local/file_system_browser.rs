use super::{
    LocalDirEntry, LocalFileSystem, LocalStorage, WriteSession,
    open_directory_handle::open_directory_handle,
};

use crate::domain::{
    ConnectStorageError, DirEntry, DirStream, MAX_READ_FILE_AT_RANGE_SIZE,
    ReadDirError, ReadFileAtError, StartWriteFileError, Storage, StorageAccess,
    StorageAccessError, StorageConfig, StorageConnector, StorageField,
    StoragePath, StorageRegistration, WriteFileError, WriteFileSession,
};
use async_trait::async_trait;
use futures::io::{AsyncWrite, AsyncWriteExt};
use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use serde::{Deserialize, Serialize};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

/// Stores files in a browser-authorized directory.
#[derive(Clone)]
pub struct FileSystem {
    handle: JsValue,
}

impl LocalStorage {
    /// Uses an existing browser-authorized directory handle.
    pub fn from_directory_handle(handle: JsValue) -> Self {
        Self {
            file_system: FileSystem::new(handle),
        }
    }
}

impl FileSystem {
    fn new(handle: JsValue) -> Self {
        Self { handle }
    }
}

impl LocalFileSystem for FileSystem {
    fn access(&self) -> Option<&dyn StorageAccess> {
        Some(self)
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        let parts: Vec<_> = path.as_path().iter().collect();
        let directory = self
            .directory_handle(&parts)
            .await
            .map_err(|error| self.read_dir_error(error))?;
        let iterator = call(&directory, "values", &Array::new())
            .map_err(|error| self.read_dir_error(error))?;
        let storage = Self {
            handle: self.handle.clone(),
        };
        Ok(Box::pin(futures::stream::unfold(
            Some((iterator, storage)),
            |state| async move {
                let (iterator, storage) = state?;
                let result = async {
                    let next = call_async(&iterator, "next", &Array::new())
                        .await
                        .map_err(|error| storage.read_dir_error(error))?;
                    let done = Reflect::get(&next, &JsValue::from_str("done"))
                        .map_err(|error| storage.read_dir_error(error))?;
                    if done.as_bool().unwrap_or(false) {
                        return Ok(None);
                    }
                    let entry =
                        Reflect::get(&next, &JsValue::from_str("value"))
                            .map_err(|error| storage.read_dir_error(error))?;
                    let name = Reflect::get(&entry, &JsValue::from_str("name"))
                        .map_err(|error| storage.read_dir_error(error))?
                        .as_string()
                        .ok_or_else(|| ReadDirError::Unknown {
                            message: "directory entry has no name".to_owned(),
                        })?;
                    let kind = Reflect::get(&entry, &JsValue::from_str("kind"))
                        .map_err(|error| storage.read_dir_error(error))?
                        .as_string()
                        .ok_or_else(|| ReadDirError::Unknown {
                            message: "directory entry has no kind".to_owned(),
                        })?;
                    let is_directory = match kind.as_str() {
                        "directory" => true,
                        "file" => false,
                        _ => {
                            return Err(ReadDirError::Unknown {
                                message: format!(
                                    "unknown directory entry kind: {kind}"
                                ),
                            });
                        }
                    };
                    Ok(Some(Box::new(LocalDirEntry {
                        file_name: name,
                        is_dir: is_directory,
                        size: None,
                        accessed: None,
                    }) as Box<dyn DirEntry>))
                }
                .await;
                match result {
                    Ok(Some(entry)) => {
                        Some((Ok(entry), Some((iterator, storage))))
                    }
                    Ok(None) => None,
                    Err(error) => Some((Err(error), None)),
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
        if range.start > range.end || range.end > 9_007_199_254_740_991 {
            return Err(ReadFileAtError::RangeNotSatisfiable);
        }
        let file_handle = self
            .file_handle(path, false)
            .await
            .map_err(|error| self.read_file_error(error))?;
        let file = call_async(&file_handle, "getFile", &Array::new())
            .await
            .map_err(|error| self.read_file_error(error))?;
        let mut offset = range.start;
        while offset < range.end {
            let end = offset
                + (range.end - offset).min(MAX_READ_FILE_AT_RANGE_SIZE as u64);
            let slice = call(
                &file,
                "slice",
                &Array::of2(
                    &JsValue::from_f64(offset as f64),
                    &JsValue::from_f64(end as f64),
                ),
            )
            .map_err(|error| self.read_file_error(error))?;
            let buffer = call_async(&slice, "arrayBuffer", &Array::new())
                .await
                .map_err(|error| self.read_file_error(error))?;
            let bytes = Uint8Array::new(&buffer).to_vec();
            if bytes.is_empty() {
                break;
            }
            if bytes.len() as u64 > end - offset {
                return Err(ReadFileAtError::Unknown {
                    message: "provider returned too much data".into(),
                });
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
        let file_handle = self
            .file_handle(path, true)
            .await
            .map_err(|error| self.start_write_file_error(error))?;
        let writable =
            call_async(&file_handle, "createWritable", &Array::new())
                .await
                .map_err(|error| self.start_write_file_error(error))?;
        Ok(Box::new(WriteSession::new(self, writable)))
    }
}

impl FileSystem {
    fn error_name(&self, error: &JsValue) -> Option<String> {
        let name = Reflect::get(error, &JsValue::from_str("name"))
            .ok()
            .and_then(|value| value.as_string());
        name
    }

    fn read_dir_error(&self, error: JsValue) -> ReadDirError {
        match self.error_name(&error).as_deref() {
            Some("NotFoundError") => ReadDirError::NotFound,
            Some("NotAllowedError") => ReadDirError::PermissionDenied,
            Some("TypeMismatchError") => ReadDirError::NotADirectory,
            _ => ReadDirError::Unknown {
                message: js_message(&error),
            },
        }
    }

    fn read_file_error(&self, error: JsValue) -> ReadFileAtError {
        match self.error_name(&error).as_deref() {
            Some("NotFoundError") => ReadFileAtError::NotFound,
            Some("NotAllowedError") => ReadFileAtError::PermissionDenied,
            Some("TypeMismatchError") => ReadFileAtError::NotAFile,
            _ => ReadFileAtError::Unknown {
                message: js_message(&error),
            },
        }
    }

    fn start_write_file_error(&self, error: JsValue) -> StartWriteFileError {
        match self.error_name(&error).as_deref() {
            Some("NotFoundError") => StartWriteFileError::NotFound,
            Some("NotAllowedError") => StartWriteFileError::PermissionDenied,
            Some("TypeMismatchError") => StartWriteFileError::NotAFile,
            _ => StartWriteFileError::Failed {
                message: js_message(&error),
            },
        }
    }

    pub fn write_error(&self, error: JsValue) -> WriteFileError {
        match self.error_name(&error).as_deref() {
            Some("NotFoundError") => WriteFileError::NotFound,
            Some("NotAllowedError") => WriteFileError::PermissionDenied,
            Some("TypeMismatchError") => WriteFileError::NotAFile,
            _ => WriteFileError::Failed {
                message: js_message(&error),
            },
        }
    }

    async fn directory_handle(
        &self,
        directories: &[&std::ffi::OsStr],
    ) -> Result<JsValue, JsValue> {
        let mut parent = self.handle.clone();
        for directory in directories {
            let name = directory
                .to_str()
                .ok_or_else(|| JsValue::from_str("path is not UTF-8"))?;
            parent = call_async(
                &parent,
                "getDirectoryHandle",
                &Array::of1(&JsValue::from_str(name)),
            )
            .await?;
        }
        Ok(parent)
    }

    async fn file_handle(
        &self,
        path: StoragePath,
        create: bool,
    ) -> Result<JsValue, JsValue> {
        let parts: Vec<_> = path.as_path().iter().collect();
        let (name, directories) = parts
            .split_last()
            .ok_or_else(|| JsValue::from_str("file path is empty"))?;
        let parent = self.directory_handle(directories).await?;
        let name = name
            .to_str()
            .ok_or_else(|| JsValue::from_str("path is not UTF-8"))?;
        let options = Object::new();
        Reflect::set(
            &options,
            &JsValue::from_str("create"),
            &JsValue::from_bool(create),
        )?;
        call_async(
            &parent,
            "getFileHandle",
            &Array::of2(&JsValue::from_str(name), &options),
        )
        .await
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct BrowserStorageConfig;

inventory::submit! { StorageRegistration::new::<BrowserStorageConfig>() }

impl StorageConfig for BrowserStorageConfig {
    fn tag() -> &'static str {
        "browser"
    }

    fn label() -> Option<&'static str> {
        Some("Local folder")
    }

    fn fields() -> &'static [StorageField] {
        &[StorageField::Directory { label: "Folder" }]
    }

    fn kind(&self) -> &'static str {
        Self::tag()
    }

    fn create_connector(&self, identity: String) -> Box<dyn StorageConnector> {
        Box::new(BrowserStorageConnector {
            identity: JsValue::from_str(&identity),
        })
    }
}

struct BrowserStorageConnector {
    identity: JsValue,
}

#[async_trait(?Send)]
impl StorageConnector for BrowserStorageConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        let directory = open_directory_handle(&self.identity, None)
            .await
            .map_err(|error| ConnectStorageError::Failed {
                kind: "browser",
                message: format!(
                    "could not read saved directory handle: {}",
                    js_message(&error)
                ),
            })?;
        if directory.is_null() || directory.is_undefined() {
            return Err(ConnectStorageError::MissingInput {
                kind: "browser",
                input: "directory handle",
            });
        }
        Ok(Box::new(LocalStorage::from_directory_handle(directory)))
    }
}

async fn call_async(
    receiver: &JsValue,
    method: &str,
    args: &Array,
) -> Result<JsValue, JsValue> {
    let promise: Promise =
        call(receiver, method, args)?.dyn_into().map_err(|_| {
            JsValue::from_str("browser API did not return a promise")
        })?;
    JsFuture::from(promise).await
}

pub fn call(
    receiver: &JsValue,
    method: &str,
    args: &Array,
) -> Result<JsValue, JsValue> {
    let function: Function =
        Reflect::get(receiver, &JsValue::from_str(method))?
            .dyn_into()
            .map_err(|_| {
                JsValue::from_str("browser API method is unavailable")
            })?;
    function.apply(receiver, args)
}

fn connect_permission_error(error: JsValue) -> StorageAccessError {
    match Reflect::get(&error, &JsValue::from_str("name"))
        .ok()
        .and_then(|value| value.as_string())
        .as_deref()
    {
        Some("NotAllowedError") => StorageAccessError::PermissionDenied,
        _ => StorageAccessError::Failed {
            message: js_message(&error),
        },
    }
}

fn js_message(error: &JsValue) -> String {
    Reflect::get(error, &JsValue::from_str("message"))
        .ok()
        .and_then(|message| message.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}

#[async_trait(?Send)]
impl StorageAccess for FileSystem {
    async fn check(
        &self,
        request_permission: bool,
    ) -> Result<bool, StorageAccessError> {
        let options = Object::new();
        Reflect::set(
            &options,
            &JsValue::from_str("mode"),
            &JsValue::from_str("readwrite"),
        )
        .map_err(connect_permission_error)?;
        let mut permission =
            call_async(&self.handle, "queryPermission", &Array::of1(&options))
                .await
                .map_err(connect_permission_error)?;
        if permission.as_string().as_deref() != Some("granted")
            && request_permission
        {
            permission = call_async(
                &self.handle,
                "requestPermission",
                &Array::of1(&options),
            )
            .await
            .map_err(connect_permission_error)?;
        }
        Ok(permission.as_string().as_deref() == Some("granted"))
    }
}

#[cfg(test)]
mod tests {
    use super::{LocalStorage, ReadFileAtError, Storage, StoragePath};
    use crate::test_utils::mocks::{FakeBrowserDirectoryHandle, FakeWriter};
    use std::path::PathBuf;
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen_test]
    async fn browser_reads_bound_ranges_before_writing_to_the_sink() {
        let storage = LocalStorage::from_directory_handle(
            FakeBrowserDirectoryHandle::default().into(),
        );
        let path = StoragePath::try_from(PathBuf::from("file")).expect("path");
        let mut writer = FakeWriter::new();
        writer.max_write = 2;
        writer.pending = true;
        assert_eq!(
            storage
                .read_file_at(path.clone(), &mut writer, 2..6)
                .await
                .expect("read range"),
            4
        );
        assert_eq!(writer.bytes, [2, 3, 4, 5]);
        assert!(matches!(
            storage
                .read_file_at(
                    path,
                    &mut writer,
                    9_007_199_254_740_991..9_007_199_254_740_992
                )
                .await,
            Err(ReadFileAtError::RangeNotSatisfiable)
        ));
        assert_eq!(writer.bytes, [2, 3, 4, 5]);
    }
}
