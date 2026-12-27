#[cfg(target_arch = "wasm32")]
mod file_system_browser;
#[cfg(not(target_arch = "wasm32"))]
mod file_system_native;
#[cfg(target_arch = "wasm32")]
mod open_directory_handle;
#[cfg(target_arch = "wasm32")]
mod write_session_browser;
#[cfg(not(target_arch = "wasm32"))]
mod write_session_native;

#[cfg(target_arch = "wasm32")]
use file_system_browser::{FileSystem, connect_local};
#[cfg(not(target_arch = "wasm32"))]
use file_system_native::{FileSystem, connect_local};
#[cfg(target_arch = "wasm32")]
use write_session_browser::WriteSession;
#[cfg(not(target_arch = "wasm32"))]
use write_session_native::WriteSession;

use crate::domain::{
    ConnectStorageError, DirEntry, DirStream, ReadDirError, ReadFileAtError,
    StartWriteFileError, Storage, StorageAccess, StorageConfig,
    StorageConnector, StoragePath, WriteFileSession,
};
use futures::io::AsyncWrite;
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::time::SystemTime;

fn parse_local_source(source: &str) -> Option<(&str, Option<&str>)> {
    fn valid_component(value: &str) -> bool {
        !value.is_empty()
            && value != "."
            && value != ".."
            && !value.contains('\0')
    }

    if let Some(root) = source.strip_prefix("root:") {
        let (root_key, child_name) = root.split_once('/')?;
        let bytes = root_key.as_bytes();
        if bytes.len() != 36
            || !bytes.iter().enumerate().all(|(index, byte)| match index {
                8 | 13 | 18 | 23 => *byte == b'-',
                14 => *byte == b'4',
                19 => matches!(*byte, b'8' | b'9' | b'a' | b'b' | b'A' | b'B'),
                _ => byte.is_ascii_hexdigit(),
            })
            || !valid_component(child_name)
            || child_name.contains(['/', '\\'])
        {
            return None;
        }
        return Some((root_key, Some(child_name)));
    }

    let bytes = source.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    let unc = source.starts_with("\\\\") || source.starts_with("//");
    let unix = source.starts_with('/') && !unc;
    if !drive && !unc && !unix {
        return None;
    }
    let windows = drive || unc;
    let separator = |c| c == '/' || (windows && c == '\\');
    let prefix_len = if drive {
        3
    } else if unc {
        2
    } else {
        1
    };
    let relative = source[prefix_len..].trim_end_matches(separator);
    let path = &source[..prefix_len + relative.len()];
    if relative.is_empty() {
        return (!unc).then_some((path, None));
    }

    let mut parts = relative.split(separator);
    if !parts.clone().all(|part| {
        valid_component(part)
            && (!windows
                || (!part.contains([':', '*', '?', '"', '<', '>', '|'])
                    && !part.ends_with(['.', ' '])))
    }) {
        return None;
    }

    if unc {
        parts.next()?;
        parts.next()?;
        if parts.next().is_none() {
            return Some((path, None));
        }
    }

    let (parent, child) = path.rsplit_once(separator)?;
    let parent = if parent.len() < prefix_len {
        &path[..prefix_len]
    } else {
        parent
    };
    Some((parent, Some(child)))
}

#[derive(Clone, Deserialize, Serialize)]
struct LocalStorageConfig {
    path: String,
}

#[typetag::serde(name = "local")]
impl StorageConfig for LocalStorageConfig {
    fn create_connector(&self, _identity: String) -> Box<dyn StorageConnector> {
        Box::new(LocalStorageConnector {
            path: self.path.clone(),
        })
    }

    fn kind(&self) -> &'static str {
        "local"
    }
}

struct LocalStorageConnector {
    path: String,
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for LocalStorageConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        connect_local(&self.path).await
    }
}

trait LocalFileSystem {
    fn access(&self) -> Option<&dyn StorageAccess> {
        None
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError>;

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError>;

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError>;
}

struct LocalDirEntry {
    file_name: String,
    is_dir: bool,
    size: Option<u64>,
    accessed: Option<SystemTime>,
}

impl DirEntry for LocalDirEntry {
    fn file_name(&self) -> String {
        self.file_name.clone()
    }

    fn is_dir(&self) -> bool {
        self.is_dir
    }

    fn size(&self) -> Option<u64> {
        self.size
    }

    fn accessed(&self) -> Option<SystemTime> {
        self.accessed
    }
}

/// Provides storage rooted at a local directory.
#[derive(Clone)]
pub struct LocalStorage {
    file_system: FileSystem,
}

impl std::fmt::Debug for LocalStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalStorage").finish_non_exhaustive()
    }
}

#[async_trait::async_trait(?Send)]
impl Storage for LocalStorage {
    fn access(&self) -> Option<&dyn StorageAccess> {
        self.file_system.access()
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        self.file_system.read_dir(path).await
    }

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        self.file_system.read_file_at(path, writer, range).await
    }

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        self.file_system.start_write_file(path).await
    }
}

#[cfg(test)]
mod tests {
    use super::parse_local_source;

    #[test]
    fn parses_portable_and_cross_platform_absolute_sources() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(
            parse_local_source(&format!("root:{id}/notes")),
            Some((id, Some("notes")))
        );
        for (source, parent, child) in [
            ("/notes", "/", "notes"),
            ("/home/user/notes", "/home/user", "notes"),
            ("/home/user:work/notes:old/", "/home/user:work", "notes:old"),
            (r"C:\notes", "C:\\", "notes"),
            (r"C:\Users\notes", r"C:\Users", "notes"),
            ("C:/Users/notes", "C:/Users", "notes"),
            (r"C:\Users/notes", r"C:\Users", "notes"),
            (r"\\server\share\notes", r"\\server\share", "notes"),
            ("//server/share/notes", "//server/share", "notes"),
        ] {
            assert_eq!(parse_local_source(source), Some((parent, Some(child))));
        }
        for root in ["/", "C:\\", r"\\server\share"] {
            assert_eq!(parse_local_source(root), Some((root, None)));
        }
    }

    #[test]
    fn rejects_invalid_sources_and_traversal() {
        for source in [
            "notes",
            "/../notes",
            "/a/./notes",
            "/a//notes",
            r"C:notes",
            r"C:\..\notes",
            r"C:\a..\notes",
            r"\\server",
            r"\\?\C:\notes",
            r"C:\parent\name:stream",
            "root:550e8400-e29b-11d4-a716-446655440000/notes",
            "root:550e8400-e29b-41d4-c716-446655440000/notes",
            "root:550e8400-e29b-41d4-a716-446655440000/..",
            "root:550e8400-e29b-41d4-a716-446655440000/a\\b",
            "binding:550e8400-e29b-41d4-a716-446655440000/notes",
        ] {
            assert_eq!(parse_local_source(source), None, "{source}");
        }
    }
}
