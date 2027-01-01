use super::{
    LocalDirEntry, LocalFileSystem, LocalStorage, WriteSession,
    open_directory_handle::open_directory_handle, parse_path,
};

use crate::domain::{
    AccessMode, AuthorizationError, ConnectStorageError, DirEntry, DirStream,
    MAX_READ_FILE_AT_RANGE_SIZE, ReadDirError, ReadFileAtError,
    StartWriteFileError, StorageAccess, StorageAccessError, StoragePath,
    WriteFileError, WriteFileSession,
};
use async_trait::async_trait;
use futures::io::{AsyncWrite, AsyncWriteExt};
use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use std::path::Path;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

/// Stores files in a browser-authorized directory.
#[derive(Clone)]
pub struct FileSystem {
    handle: JsValue,
    child: Option<String>,
    directory: StoragePath,
}

impl LocalStorage {
    /// Uses an existing browser-authorized directory handle.
    pub fn from_directory_handle(handle: JsValue) -> Self {
        Self {
            file_system: FileSystem {
                handle,
                child: None,
                directory: StoragePath::root(),
            },
        }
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
        let directory = self
            .directory_handle(path.as_path())
            .await
            .map_err(read_dir_error)?;
        let iterator = call(&directory, "values", &Array::new())
            .map_err(read_dir_error)?;
        Ok(Box::pin(futures::stream::unfold(
            Some(iterator),
            |state| async move {
                let iterator = state?;
                let result = async {
                    let next = call_async(&iterator, "next", &Array::new())
                        .await
                        .map_err(read_dir_error)?;
                    let done = Reflect::get(&next, &JsValue::from_str("done"))
                        .map_err(read_dir_error)?;
                    if done.as_bool().unwrap_or(false) {
                        return Ok(None);
                    }
                    let entry =
                        Reflect::get(&next, &JsValue::from_str("value"))
                            .map_err(read_dir_error)?;
                    let name = Reflect::get(&entry, &JsValue::from_str("name"))
                        .map_err(read_dir_error)?
                        .as_string()
                        .ok_or_else(|| ReadDirError::Unknown {
                            message: "directory entry has no name".to_owned(),
                        })?;
                    let kind = Reflect::get(&entry, &JsValue::from_str("kind"))
                        .map_err(read_dir_error)?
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
                    Ok(Some(entry)) => Some((Ok(entry), Some(iterator))),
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

    async fn create_directory(
        &self,
        path: StoragePath,
    ) -> Result<(), AuthorizationError> {
        let (directories, name) =
            entry_path(path.as_path()).ok_or(AuthorizationError::Setup)?;
        let parent = self
            .directory_handle(directories)
            .await
            .map_err(authorization_error)?;
        // The browser has no exclusive create, so check for an existing entry.
        match resolve_child_directory(&parent, name).await {
            Ok(_) => return Err(AuthorizationError::Setup),
            Err(error)
                if error_name(&error).as_deref() == Some("NotFoundError") => {}
            Err(error) => return Err(authorization_error(error)),
        }
        let options = Object::new();
        Reflect::set(&options, &"create".into(), &JsValue::TRUE)
            .map_err(authorization_error)?;
        call_async(
            &parent,
            "getDirectoryHandle",
            &Array::of2(&JsValue::from_str(name), &options),
        )
        .await
        .map_err(authorization_error)?;
        Ok(())
    }
}

impl FileSystem {
    fn read_file_error(&self, error: JsValue) -> ReadFileAtError {
        match error_name(&error).as_deref() {
            Some("NotFoundError") => ReadFileAtError::NotFound,
            Some("NotAllowedError") => ReadFileAtError::PermissionDenied,
            Some("TypeMismatchError") => ReadFileAtError::NotAFile,
            _ => ReadFileAtError::Unknown {
                message: js_message(&error),
            },
        }
    }

    fn start_write_file_error(&self, error: JsValue) -> StartWriteFileError {
        match error_name(&error).as_deref() {
            Some("NotFoundError") => StartWriteFileError::NotFound,
            Some("NotAllowedError") => StartWriteFileError::PermissionDenied,
            Some("TypeMismatchError") => StartWriteFileError::NotAFile,
            _ => StartWriteFileError::Failed {
                message: js_message(&error),
            },
        }
    }

    pub fn write_error(&self, error: JsValue) -> WriteFileError {
        match error_name(&error).as_deref() {
            Some("NotFoundError") => WriteFileError::NotFound,
            Some("NotAllowedError") => WriteFileError::PermissionDenied,
            Some("TypeMismatchError") => WriteFileError::NotAFile,
            _ => WriteFileError::Failed {
                message: js_message(&error),
            },
        }
    }

    async fn directory_handle(&self, path: &Path) -> Result<JsValue, JsValue> {
        let mut parent = self.handle.clone();
        if let Some(child) = &self.child {
            parent = resolve_child_directory(&parent, child).await?;
        }
        for directory in self.directory.as_path().iter().chain(path.iter()) {
            let name = directory
                .to_str()
                .ok_or_else(|| JsValue::from_str("path is not UTF-8"))?;
            parent = resolve_child_directory(&parent, name).await?;
        }
        Ok(parent)
    }

    async fn file_handle(
        &self,
        path: StoragePath,
        create: bool,
    ) -> Result<JsValue, JsValue> {
        let (directories, name) =
            entry_path(path.as_path()).ok_or_else(|| {
                JsValue::from_str("file path is empty or not UTF-8")
            })?;
        let parent = self.directory_handle(directories).await?;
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

fn entry_path(path: &Path) -> Option<(&Path, &str)> {
    Some((path.parent()?, path.file_name()?.to_str()?))
}

pub async fn connect_local(
    path: &str,
    directory: StoragePath,
) -> Result<LocalStorage, ConnectStorageError> {
    let parsed =
        parse_path(path).ok_or_else(|| ConnectStorageError::Failed {
            kind: "local",
            message: "invalid local source path".into(),
        })?;
    let handle = open_directory_handle(&JsValue::from_str(parsed.root_key))
        .await
        .map_err(|error| ConnectStorageError::Failed {
            kind: "local",
            message: format!(
                "could not read saved directory handle: {}",
                js_message(&error)
            ),
        })?;
    if handle.is_null() || handle.is_undefined() {
        return Err(ConnectStorageError::MissingInput {
            kind: "local",
            input: "directory handle",
        });
    }
    Ok(LocalStorage {
        file_system: FileSystem {
            handle,
            child: parsed.child_name.map(str::to_owned),
            directory,
        },
    })
}

pub async fn resolve_child_directory(
    parent: &JsValue,
    child: &str,
) -> Result<JsValue, JsValue> {
    call_async(
        parent,
        "getDirectoryHandle",
        &Array::of1(&JsValue::from_str(child)),
    )
    .await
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

fn error_name(error: &JsValue) -> Option<String> {
    Reflect::get(error, &"name".into()).ok()?.as_string()
}

fn read_dir_error(error: JsValue) -> ReadDirError {
    match error_name(&error).as_deref() {
        Some("NotFoundError") => ReadDirError::NotFound,
        Some("NotAllowedError") => ReadDirError::PermissionDenied,
        Some("TypeMismatchError") => ReadDirError::NotADirectory,
        _ => ReadDirError::Unknown {
            message: js_message(&error),
        },
    }
}

fn authorization_error(error: JsValue) -> AuthorizationError {
    match error_name(&error).as_deref() {
        Some("NotAllowedError") => AuthorizationError::PermissionDenied,
        Some("NotFoundError" | "TypeMismatchError" | "TypeError") => {
            AuthorizationError::Setup
        }
        _ => AuthorizationError::Temporary,
    }
}

fn connect_permission_error(error: JsValue) -> StorageAccessError {
    match error_name(&error).as_deref() {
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
        mode: AccessMode,
        request_permission: bool,
    ) -> Result<bool, StorageAccessError> {
        let options = Object::new();
        Reflect::set(
            &options,
            &JsValue::from_str("mode"),
            &JsValue::from_str(match mode {
                AccessMode::Read => "read",
                AccessMode::ReadWrite => "readwrite",
            }),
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
        if permission.as_string().as_deref() != Some("granted") {
            return Ok(false);
        }
        match self
            .directory_handle(Path::new(""))
            .await
            .map_err(connect_permission_error)
        {
            Ok(_) => Ok(true),
            Err(StorageAccessError::PermissionDenied)
                if !request_permission =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LocalFileSystem, LocalStorage, connect_local};
    use crate::domain::{
        AccessMode, AuthorizationError, ReadFileAtError, StartWriteFileError,
        Storage, StoragePath,
    };
    use crate::drivers::adapters::{JsFolderPicker, JsStorageConnector};
    use crate::test_utils::{
        mock_directory_handle_store,
        mocks::{FakeBrowserDirectoryHandle, FakeWriter},
    };
    use futures::{TryStreamExt, io::AsyncWriteExt};
    use js_sys::{Function, Reflect};
    use std::path::PathBuf;
    use wasm_bindgen::JsValue;
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen_test]
    async fn reconnect_defers_child_lookup_until_permission_is_granted() {
        let (restore, handles) = mock_directory_handle_store();
        let parent = Function::new_no_args(
            r#"
            const parent = {
                permission: 'prompt', lookups: 0, requests: 0,
                async queryPermission() { return this.permission; },
                async requestPermission() { this.requests++; this.permission = 'granted'; return this.permission; },
                async getDirectoryHandle(name) {
                    this.lookups++;
                    if (this.permission !== 'granted' || this.revoked) throw new DOMException('denied', 'NotAllowedError');
                    if (name !== 'child') throw new DOMException('missing', 'NotFoundError');
                    return { async getFileHandle() {
                        return { async getFile() { return { slice() {
                            return { async arrayBuffer() { return new Uint8Array([42]).buffer; } };
                        } }; } };
                    } };
                }
            };
            return parent;
            "#,
        )
        .call0(&JsValue::UNDEFINED)
        .expect("parent handle");
        handles.set(&"/workspace".into(), &parent);
        let storage = connect_local("/workspace/child", StoragePath::root())
            .await
            .expect("connect");
        let missing = connect_local("/workspace/missing", StoragePath::root())
            .await
            .expect("deferred connect");
        assert_eq!(
            Reflect::get(&parent, &"lookups".into())
                .expect("lookups")
                .as_f64(),
            Some(0.0)
        );
        let access = storage.access().expect("access");
        assert!(
            !access
                .check(AccessMode::Read, false)
                .await
                .expect("check permission")
        );
        assert!(
            access
                .check(AccessMode::Read, true)
                .await
                .expect("request permission")
        );
        assert!(
            missing
                .access()
                .expect("access")
                .check(AccessMode::Read, true)
                .await
                .is_err()
        );
        let mut writer = FakeWriter::new();
        storage
            .read_file_at(
                StoragePath::try_from(PathBuf::from("file")).expect("path"),
                &mut writer,
                0..1,
            )
            .await
            .expect("read child");
        assert_eq!(writer.bytes, [42]);
        assert_eq!(
            Reflect::get(&parent, &"requests".into())
                .expect("requests")
                .as_f64(),
            Some(1.0)
        );
        assert!(
            missing
                .access()
                .expect("access")
                .check(AccessMode::Read, false)
                .await
                .is_err()
        );
        Reflect::set(&parent, &"revoked".into(), &JsValue::TRUE)
            .expect("revoke permission");
        assert!(
            !access
                .check(AccessMode::Read, false)
                .await
                .expect("revoked while resolving child")
        );
        assert!(access.check(AccessMode::Read, true).await.is_err());
        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore IndexedDB");
    }

    #[wasm_bindgen_test]
    async fn browser_mounts_scope_and_enforces_read_only() {
        let (restore, handles) = mock_directory_handle_store();
        let scoped: JsValue = FakeBrowserDirectoryHandle::default().into();
        let root = Function::new_with_args(
            "scoped",
            r#"
            const children = new Map([['file', { kind: 'file', name: 'file' }]]);
            scoped.values = async function* () { yield* children.values(); };
            scoped.getDirectoryHandle = async (name, { create } = {}) => {
                if (!children.has(name)) {
                    if (!create) throw new DOMException('missing', 'NotFoundError');
                    children.set(name, { kind: 'directory', name });
                }
                const entry = children.get(name);
                if (entry.kind !== 'directory') throw new DOMException('file', 'TypeMismatchError');
                return entry;
            };
            const branch = (expected, child) => ({
                async getDirectoryHandle(name) {
                    if (name !== expected) throw new DOMException('missing', 'NotFoundError');
                    return child;
                }
            });
            const grants = new Set(['read']);
            return Object.assign(branch('child', branch('a', branch('b', scoped))), {
                revokeRead() { grants.delete('read'); },
                async queryPermission({ mode }) {
                    return grants.has(mode) ? 'granted' : 'prompt';
                },
                async requestPermission({ mode }) {
                    this.requestedMode = mode;
                    grants.add(mode);
                    return 'granted';
                }
            });
            "#,
        )
        .call1(&JsValue::UNDEFINED, &scoped)
        .expect("parent handle");
        handles.set(&"/workspace".into(), &root);
        let scope = StoragePath::try_from(PathBuf::from("a/b")).expect("scope");
        let picker = JsFolderPicker::new(
            r#"{"type":"local","path":"/workspace/child"}"#,
            "workspace".into(),
            false,
        )
        .expect("folder picker");
        let saved = picker
            .select("a/b", false)
            .await
            .expect("select read-only folder");
        let saved: serde_json::Value =
            serde_json::from_str(&saved).expect("saved selection");
        assert!(saved["config"].get("read_only").is_none());
        let read_only = saved["read_only"].as_bool().expect("mount setting");
        let config = saved["config"].to_string();
        let readonly =
            JsStorageConnector::new(&config, "workspace".into(), read_only)
                .expect("saved connector")
                .connect()
                .await
                .expect("connect read-only");
        let access = readonly.access().expect("access");
        assert!(
            access
                .check(AccessMode::ReadWrite, false)
                .await
                .expect("read permission")
        );
        super::call(&root, "revokeRead", &js_sys::Array::new())
            .expect("revoke read");
        assert!(
            !access
                .check(AccessMode::ReadWrite, false)
                .await
                .expect("check revoked read")
        );
        assert!(
            access
                .check(AccessMode::ReadWrite, true)
                .await
                .expect("request read permission")
        );
        assert_eq!(
            Reflect::get(&root, &"requestedMode".into())
                .expect("requested mode")
                .as_string()
                .as_deref(),
            Some("read")
        );
        assert!(
            access
                .check(AccessMode::ReadWrite, false)
                .await
                .expect("restored read permission")
        );
        let file = StoragePath::try_from(PathBuf::from("file")).expect("path");
        let mut writer = FakeWriter::new();
        readonly
            .read_file_at(file.clone(), &mut writer, 1..3)
            .await
            .expect("read within scope");
        assert_eq!(writer.bytes, [1, 2]);
        assert!(matches!(
            readonly.start_write_file(file.clone()).await,
            Err(StartWriteFileError::ReadOnly)
        ));
        let created =
            StoragePath::try_from(PathBuf::from("created")).expect("path");
        let picker =
            JsFolderPicker::new(&config, "workspace".into(), read_only)
                .expect("scoped picker");
        let denied = picker
            .create("created", None)
            .await
            .expect_err("read-only picker");
        assert_eq!(
            Reflect::get(&denied, &"name".into())
                .expect("error name")
                .as_string()
                .as_deref(),
            Some("PermissionDeniedError")
        );

        let writable = connect_local("/workspace/child", scope)
            .await
            .expect("connect writable");
        let access = writable.access().expect("access");
        assert!(
            !access
                .check(AccessMode::ReadWrite, false)
                .await
                .expect("write permission")
        );
        assert!(
            access
                .check(AccessMode::ReadWrite, true)
                .await
                .expect("request write permission")
        );
        assert_eq!(
            Reflect::get(&root, &"requestedMode".into())
                .expect("requested mode")
                .as_string()
                .as_deref(),
            Some("readwrite")
        );
        let mut session = writable
            .start_write_file(file.clone())
            .await
            .expect("start write within scope");
        session.write_all(b"scoped").await.expect("write");
        session.finish().await.expect("commit");
        let mut writer = FakeWriter::new();
        readonly
            .read_file_at(file.clone(), &mut writer, 0..6)
            .await
            .expect("read committed data");
        assert_eq!(writer.bytes, b"scoped");
        writable
            .file_system
            .create_directory(created.clone())
            .await
            .expect("create within scope");
        assert_eq!(
            writable.file_system.create_directory(created).await,
            Err(AuthorizationError::Setup)
        );
        assert_eq!(
            writable.file_system.create_directory(file).await,
            Err(AuthorizationError::Setup)
        );
        let entries = writable
            .read_dir(StoragePath::root())
            .await
            .expect("list scoped root")
            .try_collect::<Vec<_>>()
            .await
            .expect("list entries");
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.file_name(), entry.is_dir()))
                .collect::<Vec<_>>(),
            [("file".to_owned(), false), ("created".to_owned(), true)]
        );
        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore IndexedDB");
    }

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
