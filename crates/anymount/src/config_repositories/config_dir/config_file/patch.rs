use std::io::Write;

#[cfg(windows)]
use windows::Win32::{
    Foundation::{HANDLE, HLOCAL, LocalFree},
    Security::{
        ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, EqualSid, GROUP_SECURITY_INFORMATION,
        GetAclInformation, GetSecurityDescriptorControl,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SE_DACL_PROTECTED,
    },
};

use super::{ConfigFile, ConfigFormat};
use crate::domain::{CredentialEdit, CredentialUpdate, SaveCredentialsError};

impl ConfigFile {
    pub fn patch(
        &self,
        baseline: &mut String,
        update: CredentialUpdate,
    ) -> Result<(), SaveCredentialsError> {
        // A replaced alias must be loaded again before saving to it.
        if self
            .entry
            .canonicalize()
            .map_err(|_| SaveCredentialsError)?
            != self.target
        {
            return Err(SaveCredentialsError);
        }
        let repository = self.entry.parent().ok_or(SaveCredentialsError)?;
        let directory = self.target.parent().ok_or(SaveCredentialsError)?;
        let owners: &[&std::path::Path] = if directory == repository {
            &[repository]
        } else {
            &[repository, directory]
        };
        let contents = self
            .contents(owners, true)
            .map_err(|_| SaveCredentialsError)?;
        let replacement =
            replace_storage(self.format, baseline, &contents, update)?;
        #[cfg(unix)]
        let mut temporary = tempfile::NamedTempFile::new_in(directory)
            .map_err(|_| SaveCredentialsError)?;
        #[cfg(windows)]
        let mut temporary = secure_windows_temp(&self.target, directory)
            .map_err(|_| SaveCredentialsError)?;
        temporary
            .write_all(replacement.as_bytes())
            .map_err(|_| SaveCredentialsError)?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|_| SaveCredentialsError)?;
        #[cfg(unix)]
        let parent =
            std::fs::File::open(directory).map_err(|_| SaveCredentialsError)?;
        if self.entry.canonicalize().ok().as_ref() != Some(&self.target)
            || self
                .contents(owners, true)
                .map_err(|_| SaveCredentialsError)?
                != contents
        {
            return Err(SaveCredentialsError);
        }
        temporary
            .persist(&self.target)
            .map_err(|_| SaveCredentialsError)?;
        *baseline = replacement;
        #[cfg(unix)]
        sync_directory(&parent).map_err(|_| SaveCredentialsError)?;
        Ok(())
    }

    #[cfg(unix)]
    pub fn has_single_link(
        _: &std::fs::File,
        metadata: &std::fs::Metadata,
    ) -> std::io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        Ok(metadata.nlink() == 1)
    }

    #[cfg(windows)]
    pub fn has_single_link(
        file: &std::fs::File,
        _: &std::fs::Metadata,
    ) -> std::io::Result<bool> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };

        let mut information = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: The file handle is live and the output points to writable storage.
        unsafe {
            GetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                &mut information,
            )
        }
        .map_err(std::io::Error::other)?;
        Ok(information.nNumberOfLinks == 1)
    }
}

#[cfg(unix)]
fn sync_directory(directory: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    // macOS File::sync_all uses F_FULLFSYNC rather than fsync.
    loop {
        // SAFETY: The borrowed directory owns the descriptor during the call.
        if unsafe { libc::fsync(directory.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(windows)]
#[derive(Default)]
struct WindowsFileSecurity {
    descriptor: PSECURITY_DESCRIPTOR,
    owner: PSID,
    group: PSID,
    dacl: *mut ACL,
}

#[cfg(windows)]
impl WindowsFileSecurity {
    fn open(path: &std::path::Path) -> std::io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::READ_CONTROL;

        let file = std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL.0)
            .open(path)?;
        Self::read(&file)
    }

    fn read(file: &std::fs::File) -> std::io::Result<Self> {
        use std::os::windows::io::AsRawHandle;

        let mut security = Self::default();
        // SAFETY: The handle is live and outputs point to writable storage.
        unsafe {
            GetSecurityInfo(
                HANDLE(file.as_raw_handle()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION
                    | OWNER_SECURITY_INFORMATION
                    | GROUP_SECURITY_INFORMATION,
                Some(&mut security.owner),
                Some(&mut security.group),
                Some(&mut security.dacl),
                None,
                Some(&mut security.descriptor),
            )
        }
        .ok()
        .map_err(std::io::Error::other)?;
        Ok(security)
    }

    fn is_dacl_protected(&self) -> std::io::Result<bool> {
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: The live descriptor owns the control field.
        unsafe {
            GetSecurityDescriptorControl(
                self.descriptor,
                &mut control,
                &mut revision,
            )
        }
        .map_err(std::io::Error::other)?;
        Ok(control & SE_DACL_PROTECTED.0 != 0)
    }

    fn aces(&self) -> std::io::Result<Option<&[u8]>> {
        if self.dacl.is_null() {
            return Ok(None);
        }
        let mut size = ACL_SIZE_INFORMATION::default();
        // SAFETY: The live descriptor owns the ACL and the output fits `size`.
        unsafe {
            GetAclInformation(
                self.dacl,
                (&mut size as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        }
        .map_err(std::io::Error::other)?;
        let header = std::mem::size_of::<ACL>();
        // SAFETY: The ACL header is followed by the initialized ACE bytes
        // counted by GetAclInformation, without trailing free space.
        let aces = unsafe {
            std::slice::from_raw_parts(
                self.dacl.cast::<u8>().add(header),
                size.AclBytesInUse as usize - header,
            )
        };
        Ok(Some(aces))
    }

    fn matches(&self, other: &Self) -> std::io::Result<bool> {
        if self.owner.0.is_null()
            || other.owner.0.is_null()
            || self.group.0.is_null()
            || other.group.0.is_null()
        {
            return Ok(false);
        }
        // SAFETY: Both descriptors own their respective owner and group SIDs.
        let same_sids = unsafe {
            EqualSid(self.owner, other.owner).is_ok()
                && EqualSid(self.group, other.group).is_ok()
        };
        Ok(same_sids
            && self.is_dacl_protected()? == other.is_dacl_protected()?
            && self.aces()? == other.aces()?)
    }
}

#[cfg(windows)]
impl Drop for WindowsFileSecurity {
    fn drop(&mut self) {
        // SAFETY: The pointer is null or was allocated by GetSecurityInfo.
        let _ = unsafe { LocalFree(HLOCAL(self.descriptor.0)) };
    }
}

#[cfg(windows)]
fn secure_windows_temp(
    source: &std::path::Path,
    directory: &std::path::Path,
) -> std::io::Result<tempfile::NamedTempFile> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows::Win32::Security::SECURITY_ATTRIBUTES;
    use windows::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_SHARE_DELETE,
    };
    use windows::core::PCWSTR;

    let security = WindowsFileSecurity::open(source)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.descriptor.0,
        ..Default::default()
    };
    let temporary = tempfile::Builder::new().make_in(directory, |path| {
        let path: Vec<u16> =
            path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: The path and security attributes remain valid for the call.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_DELETE,
                Some(&attributes),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                HANDLE::default(),
            )
        }
        .map_err(|error| {
            std::io::Error::from_raw_os_error(error.code().0 & 0xffff)
        })?;
        // SAFETY: CreateFileW returned a newly owned file handle.
        Ok(unsafe { std::fs::File::from_raw_handle(handle.0) })
    })?;
    // Creation can recompute inherited ACEs. Reject any change before writing;
    // the same-directory rename carries this descriptor to the final name.
    if !security.matches(&WindowsFileSecurity::read(temporary.as_file())?)? {
        return Err(std::io::Error::other(
            "replacement file security differs from the original",
        ));
    }
    Ok(temporary)
}

fn replace_storage(
    format: ConfigFormat,
    baseline: &str,
    contents: &str,
    update: CredentialUpdate,
) -> Result<String, SaveCredentialsError> {
    match format {
        ConfigFormat::Json => {
            let mut document: serde_json::Value =
                serde_json::from_str(contents)
                    .map_err(|_| SaveCredentialsError)?;
            let previous: serde_json::Value = serde_json::from_str(baseline)
                .map_err(|_| SaveCredentialsError)?;
            compare_credentials(
                &previous,
                &document,
                &update.fields,
                |node, key| node.get(key),
            )?;
            StorageNode::Json(
                document.get_mut("storage").ok_or(SaveCredentialsError)?,
            )
            .apply(update)?;
            serde_json::to_string_pretty(&document)
                .map_err(|_| SaveCredentialsError)
        }
        ConfigFormat::Toml => {
            let mut document: toml::Value =
                toml::from_str(contents).map_err(|_| SaveCredentialsError)?;
            let previous: toml::Value =
                toml::from_str(baseline).map_err(|_| SaveCredentialsError)?;
            compare_credentials(
                &previous,
                &document,
                &update.fields,
                |node, key| node.get(key),
            )?;
            StorageNode::Toml(
                document.get_mut("storage").ok_or(SaveCredentialsError)?,
            )
            .apply(update)?;
            toml::to_string_pretty(&document).map_err(|_| SaveCredentialsError)
        }
        ConfigFormat::Yaml => {
            let mut document: serde_yaml::Value =
                serde_yaml::from_str(contents)
                    .map_err(|_| SaveCredentialsError)?;
            let previous: serde_yaml::Value = serde_yaml::from_str(baseline)
                .map_err(|_| SaveCredentialsError)?;
            compare_credentials(
                &previous,
                &document,
                &update.fields,
                |node, key| node.get(key),
            )?;
            StorageNode::Yaml(
                document.get_mut("storage").ok_or(SaveCredentialsError)?,
            )
            .apply(update)?;
            serde_yaml::to_string(&document).map_err(|_| SaveCredentialsError)
        }
    }
}

fn compare_credentials<T: PartialEq>(
    baseline: &T,
    current: &T,
    fields: &[CredentialEdit],
    get: impl for<'a> Fn(&'a T, &str) -> Option<&'a T>,
) -> Result<(), SaveCredentialsError> {
    let baseline = get(baseline, "storage").ok_or(SaveCredentialsError)?;
    let current = get(current, "storage").ok_or(SaveCredentialsError)?;
    if get(baseline, "type") != get(current, "type") {
        return Err(SaveCredentialsError);
    }
    for CredentialEdit { path, .. } in fields {
        let value =
            |node| path.iter().try_fold(node, |node, key| get(node, key));
        if value(baseline) != value(current) {
            return Err(SaveCredentialsError);
        }
    }
    Ok(())
}

enum StorageNode<'a> {
    Json(&'a mut serde_json::Value),
    Toml(&'a mut toml::Value),
    Yaml(&'a mut serde_yaml::Value),
}

impl StorageNode<'_> {
    fn apply(
        &mut self,
        update: CredentialUpdate,
    ) -> Result<(), SaveCredentialsError> {
        let provider = match self {
            Self::Json(node) => {
                node.get("type").and_then(serde_json::Value::as_str)
            }
            Self::Toml(node) => node.get("type").and_then(toml::Value::as_str),
            Self::Yaml(node) => {
                node.get("type").and_then(serde_yaml::Value::as_str)
            }
        };
        if provider != Some(update.storage_type) {
            return Err(SaveCredentialsError);
        }
        for CredentialEdit { path, value } in update.fields {
            if path.is_empty() || path[0] == "type" {
                return Err(SaveCredentialsError);
            }
            self.edit(path, value)?;
        }
        Ok(())
    }

    fn edit(
        &mut self,
        path: &[&str],
        value: Option<serde_json::Value>,
    ) -> Result<(), SaveCredentialsError> {
        let (&key, tail) = path.split_first().ok_or(SaveCredentialsError)?;
        if !tail.is_empty() {
            if let Some(mut child) = self.child(key, value.is_some())? {
                child.edit(tail, value)?;
            }
            return Ok(());
        }
        match self {
            Self::Json(node) => {
                let map = node.as_object_mut().ok_or(SaveCredentialsError)?;
                if let Some(value) = value {
                    map.insert(key.into(), value);
                } else {
                    map.remove(key);
                }
            }
            Self::Toml(node) => {
                let map = node.as_table_mut().ok_or(SaveCredentialsError)?;
                if let Some(value) = value {
                    map.insert(
                        key.into(),
                        toml::Value::try_from(value)
                            .map_err(|_| SaveCredentialsError)?,
                    );
                } else {
                    map.remove(key);
                }
            }
            Self::Yaml(node) => {
                let map = node.as_mapping_mut().ok_or(SaveCredentialsError)?;
                if let Some(value) = value {
                    map.insert(
                        key.into(),
                        serde_yaml::to_value(value)
                            .map_err(|_| SaveCredentialsError)?,
                    );
                } else {
                    map.remove(key);
                }
            }
        }
        Ok(())
    }

    fn child(
        &mut self,
        key: &str,
        create: bool,
    ) -> Result<Option<StorageNode<'_>>, SaveCredentialsError> {
        match self {
            Self::Json(node) => {
                let map = node.as_object_mut().ok_or(SaveCredentialsError)?;
                if create {
                    let child =
                        map.entry(key).or_insert(serde_json::Value::Null);
                    if child.is_null() {
                        *child = serde_json::Value::Object(Default::default());
                    }
                    Ok(Some(StorageNode::Json(child)))
                } else {
                    Ok(map
                        .get_mut(key)
                        .filter(|child| !child.is_null())
                        .map(StorageNode::Json))
                }
            }
            Self::Toml(node) => {
                let map = node.as_table_mut().ok_or(SaveCredentialsError)?;
                let child = if create {
                    Some(map.entry(key).or_insert_with(|| {
                        toml::Value::Table(Default::default())
                    }))
                } else {
                    map.get_mut(key)
                };
                Ok(child.map(StorageNode::Toml))
            }
            Self::Yaml(node) => {
                let map = node.as_mapping_mut().ok_or(SaveCredentialsError)?;
                if create {
                    let child = map
                        .entry(key.into())
                        .or_insert(serde_yaml::Value::Null);
                    if child.is_null() {
                        *child = serde_yaml::Value::Mapping(Default::default());
                    }
                    Ok(Some(StorageNode::Yaml(child)))
                } else {
                    Ok(map
                        .get_mut(key)
                        .filter(|child| !child.is_null())
                        .map(StorageNode::Yaml))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storages::onedrive::ANYMOUNT_AZURE_APP_CLIENT_ID;
    use crate::{ConfigRepository, config_repositories::ConfigDir};
    use tempfile::TempDir;

    fn renewed_config(generation: u64, access_token: &str) -> CredentialUpdate {
        let fields = vec![
            CredentialEdit {
                path: &["access_token"],
                value: Some(access_token.into()),
            },
            CredentialEdit {
                path: &["refresh_token"],
                value: Some("replacement-refresh".into()),
            },
            CredentialEdit {
                path: &["expires_at"],
                value: Some(2000000000u64.into()),
            },
            CredentialEdit {
                path: &["binding", "client_id"],
                value: Some(ANYMOUNT_AZURE_APP_CLIENT_ID.into()),
            },
            CredentialEdit {
                path: &["client_id"],
                value: None,
            },
            CredentialEdit {
                path: &["binding", "legacy"],
                value: None,
            },
        ];
        CredentialUpdate {
            generation,
            storage_type: "onedrive",
            fields,
        }
    }

    #[test]
    fn json_null_is_distinct_from_explicit_removal() {
        let original =
            r#"{"storage":{"type":"test","keep":"old","remove":"old"}}"#;
        let replacement = replace_storage(
            ConfigFormat::Json,
            original,
            original,
            CredentialUpdate {
                generation: 1,
                storage_type: "test",
                fields: vec![
                    CredentialEdit {
                        path: &["keep"],
                        value: Some(serde_json::Value::Null),
                    },
                    CredentialEdit {
                        path: &["remove"],
                        value: None,
                    },
                ],
            },
        )
        .expect("patch JSON credentials");
        let saved: serde_json::Value =
            serde_json::from_str(&replacement).expect("patched JSON");
        assert_eq!(
            saved["storage"].get("keep"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(saved["storage"].get("remove"), None);
    }

    #[cfg(windows)]
    fn windows_dacl(path: &std::path::Path) -> (bool, String) {
        use windows::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW,
            SDDL_REVISION_1,
        };
        use windows::core::PWSTR;

        let security =
            WindowsFileSecurity::open(path).expect("read descriptor");
        let mut text = PWSTR::null();
        // SAFETY: The descriptor is valid and Windows allocates the text.
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                security.descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                None,
            )
            .expect("format DACL");
            let result = text.to_string();
            let _ = LocalFree(HLOCAL(text.0.cast()));
            let mut sddl = result.expect("DACL string");
            let first_ace = sddl.find('(').expect("DACL ACEs");
            let protected = sddl[..first_ace].contains('P');
            let aces = sddl.split_off(first_ace);
            (protected, aces)
        }
    }

    #[cfg(windows)]
    fn set_protected_windows_dacl(
        path: &std::path::Path,
        rules: windows::core::PCWSTR,
    ) {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::{
            Foundation::BOOL,
            Security::{
                Authorization::{
                    ConvertStringSecurityDescriptorToSecurityDescriptorW,
                    SDDL_REVISION_1, SetNamedSecurityInfoW,
                },
                GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
            },
        };
        use windows::core::PCWSTR;

        let wide_path: Vec<u16> =
            path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut security = WindowsFileSecurity::default();
        // SAFETY: The string is terminated, the output descriptor is owned by
        // `security`, and its DACL remains live through SetNamedSecurityInfoW.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                rules,
                SDDL_REVISION_1,
                &mut security.descriptor,
                None,
            )
            .expect("create test descriptor");
            let mut present = BOOL::default();
            let mut defaulted = BOOL::default();
            GetSecurityDescriptorDacl(
                security.descriptor,
                &mut present,
                &mut security.dacl,
                &mut defaulted,
            )
            .expect("get test DACL");
            assert!(present.as_bool() && !security.dacl.is_null());
            SetNamedSecurityInfoW(
                PCWSTR(wide_path.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                PSID::default(),
                PSID::default(),
                Some(security.dacl),
                None,
            )
            .ok()
            .expect("set DACL");
        }
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "current_thread")]
    async fn save_preserves_restrictive_windows_acl() {
        use windows::core::w;

        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive"}}"#,
        )
        .expect("write config");
        set_protected_windows_dacl(&path, w!("D:P(A;;FA;;;OW)"));
        let expected = windows_dacl(&path);
        assert!(expected.0);
        let temporary =
            secure_windows_temp(&path, directory.path()).expect("secure temp");
        assert_eq!(windows_dacl(temporary.path()), expected);
        assert!(std::fs::read(temporary.path()).is_err());

        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("demo").expect("load record");
        repository
            .save_update(
                record.record_id().expect("record ID").as_ref(),
                renewed_config(1, "replacement-access"),
            )
            .await
            .expect("save credentials");
        assert_eq!(windows_dacl(&path), expected);
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(path).expect("read saved config"),
        )
        .expect("json");
        assert_eq!(saved["storage"]["access_token"], "replacement-access");
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "current_thread")]
    async fn save_preserves_windows_acl_inheritance() {
        use windows::core::w;

        let directory = TempDir::new().expect("temporary directory");
        set_protected_windows_dacl(directory.path(), w!("D:P(A;OICI;FA;;;OW)"));
        let path = directory.path().join("demo.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive"}}"#,
        )
        .expect("write inheriting config");
        let sibling = directory.path().join("sibling.txt");
        std::fs::write(&sibling, "").expect("write inheriting sibling");
        let expected = windows_dacl(&path);
        assert!(!expected.0);
        assert_eq!(windows_dacl(&sibling), expected);

        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("demo").expect("load record");
        repository
            .save_update(
                record.record_id().expect("record ID").as_ref(),
                renewed_config(1, "replacement-access"),
            )
            .await
            .expect("save credentials");
        drop(record);
        assert_eq!(windows_dacl(&path), expected);
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&path).expect("read saved config"),
        )
        .expect("json");
        assert_eq!(saved["storage"]["access_token"], "replacement-access");

        set_protected_windows_dacl(
            directory.path(),
            w!("D:P(A;OICI;FA;;;OW)(A;OI;0x80;;;SY)"),
        );
        let inherited = windows_dacl(&sibling);
        assert_ne!(inherited, expected);
        assert_eq!(windows_dacl(&path), inherited);
    }

    #[test]
    fn rejects_ambiguous_names() {
        let directory = TempDir::new().expect("temporary directory");
        std::fs::write(
            directory.path().join("demo.json"),
            r#"{"path":"/mnt/json","storage":{"type":"empty"}}"#,
        )
        .expect("write json");
        std::fs::write(
            directory.path().join("demo.toml"),
            "path = '/mnt/toml'\n[storage]\ntype = 'empty'\n",
        )
        .expect("write toml");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        assert!(repository.find("demo").is_err());
        assert!(repository.list().next().is_none());
    }

    #[test]
    fn rejects_missing_and_path_traversal_names() {
        let directory = TempDir::new().expect("temporary directory");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        assert!(repository.find("missing").is_err());
        assert!(repository.find("../demo").is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn saves_json_preserving_mount_driver_and_unknown_fields() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        let original = serde_json::json!({
            "path": "/mnt/demo",
            "label": "untouched",
            "large_integer": serde_json::from_str::<serde_json::Value>("18446744073709551617").expect("large integer"),
            "driver": {"type": "host-extension", "cache": {"size": 9}},
            "storage": {"type": "onedrive", "access_token": "old",
                "root": "keep-root", "client_id": "obsolete",
                "binding": {"provider":"onedrive", "client_id":"obsolete",
                    "authority":"https://login.microsoftonline.com/common/oauth2/v2.0",
                    "resource":"https://graph.microsoft.com/v1.0", "legacy":"remove",
                    "future":"keep-binding-field"},
                "future": {"keep": true}}
        });
        let mut readable = original.clone();
        readable.as_object_mut().expect("object").remove("driver");
        std::fs::write(&path, serde_json::to_vec(&readable).expect("encode"))
            .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("demo").expect("load record");
        let id = record.record_id().expect("record ID").as_ref();
        std::fs::write(&path, serde_json::to_vec(&original).expect("encode"))
            .expect("add unknown driver");
        repository
            .save_update(id, renewed_config(1, "replacement-access"))
            .await
            .expect("save credentials");
        let actual: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(path).expect("read replacement"),
        )
        .expect("json format retained");
        assert_eq!(actual["path"], original["path"]);
        assert_eq!(actual["driver"], original["driver"]);
        assert_eq!(actual["label"], original["label"]);
        assert_eq!(actual["large_integer"].to_string(), "18446744073709551617");
        assert_eq!(actual["storage"]["future"]["keep"], true);
        assert_eq!(actual["storage"]["root"], "keep-root");
        assert_eq!(
            actual["storage"]["binding"]["client_id"],
            ANYMOUNT_AZURE_APP_CLIENT_ID
        );
        assert!(actual["storage"]["binding"].get("legacy").is_none());
        assert_eq!(
            actual["storage"]["binding"]["future"],
            "keep-binding-field"
        );
        assert!(actual["storage"].get("client_id").is_none());
        assert_eq!(actual["storage"]["refresh_token"], "replacement-refresh");
        assert_eq!(actual["storage"]["expires_at"], 2000000000u64);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn save_rejects_replaced_credentials_after_an_earlier_commit() {
        let directory = TempDir::new().expect("directory");
        let path = directory.path().join("demo.json");
        let config = r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0","refresh_token":"original"}}"#;
        std::fs::write(&path, config).expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("demo").expect("load");
        let id = record.record_id().expect("record ID").as_ref();
        repository
            .save_update(id, renewed_config(1, "first-renewal"))
            .await
            .expect("first credential save");
        repository
            .save_update(id, renewed_config(2, "second-renewal"))
            .await
            .expect("committed snapshot is the new baseline");
        let replacement = config.replace("original", "different-account");
        std::fs::write(&path, &replacement).expect("edit credentials");
        assert!(
            repository
                .save_update(id, renewed_config(3, "stale-owner"))
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(path).expect("config retained"),
            replacement
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn hard_links_cannot_be_loaded_or_saved_as_owned_records() {
        let directory = TempDir::new().expect("directory");
        let original = directory.path().join("demo.json");
        let alias = directory.path().join("alias.json");
        let config = r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0","refresh_token":"original"}}"#;
        std::fs::write(&original, config).expect("write config");
        std::fs::hard_link(&original, &alias).expect("hard link");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        assert!(repository.find("demo").is_err());
        assert!(repository.find("alias").is_err());

        std::fs::remove_file(&alias).expect("unlink alias");
        let record = repository.find("demo").expect("load single link");
        let id = record.record_id().expect("record ID").as_ref();
        std::fs::hard_link(&original, &alias).expect("hard link after load");
        assert!(
            repository
                .save_update(id, renewed_config(1, "uncommitted"))
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(original).expect("original remains"),
            config
        );
        assert_eq!(
            std::fs::read_to_string(alias).expect("alias remains"),
            config
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn saves_toml_preserving_mount_driver_and_unknown_fields() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.toml");
        std::fs::write(&path, "path = '/mnt/demo'\nlabel = 'untouched'\nwritten_at = 2025-01-20T06:00:00Z\n[storage]\ntype = 'onedrive'\naccess_token = 'old'\n[storage.future]\nkeep = true\n")
            .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("demo").expect("load record");
        let id = record.record_id().expect("record ID").as_ref();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open file")
            .write_all(b"[driver]\ntype = 'host-extension'\ncache = 9\n")
            .expect("add unknown driver");
        repository
            .save_update(id, renewed_config(1, "replacement-access"))
            .await
            .expect("save credentials");
        let actual: toml::Value = toml::from_str(
            &std::fs::read_to_string(path).expect("read replacement"),
        )
        .expect("toml format retained");
        assert_eq!(actual["path"].as_str(), Some("/mnt/demo"));
        assert_eq!(actual["label"].as_str(), Some("untouched"));
        assert!(actual["written_at"].as_datetime().is_some());
        assert_eq!(actual["driver"]["cache"].as_integer(), Some(9));
        assert_eq!(
            actual["storage"]["refresh_token"].as_str(),
            Some("replacement-refresh")
        );
        assert_eq!(actual["storage"]["future"]["keep"].as_bool(), Some(true));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn saves_yaml_preserving_mount_driver_and_unknown_fields() {
        for extension in ["yaml", "yml"] {
            let directory = TempDir::new().expect("temporary directory");
            let path = directory.path().join(format!("demo.{extension}"));
            std::fs::write(&path, "path: /mnt/demo\nlabel: untouched\nstorage:\n  type: onedrive\n  access_token: old\n  future: {keep: true, 7: 'numeric key'}\n")
                .expect("write config");
            let repository = ConfigDir::new(directory.path().to_path_buf());
            let record = repository.find("demo").expect("load record");
            let id = record.record_id().expect("record ID").as_ref();
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .expect("open file")
                .write_all(b"driver:\n  type: host-extension\n  cache: 9\n")
                .expect("add unknown driver");
            repository
                .save_update(id, renewed_config(1, "replacement-access"))
                .await
                .expect("save credentials");
            let actual: serde_yaml::Value = serde_yaml::from_str(
                &std::fs::read_to_string(path).expect("read replacement"),
            )
            .expect("yaml format retained");
            assert_eq!(actual["path"].as_str(), Some("/mnt/demo"));
            assert_eq!(actual["label"].as_str(), Some("untouched"));
            assert_eq!(actual["driver"]["cache"].as_i64(), Some(9));
            assert_eq!(
                actual["storage"]["refresh_token"].as_str(),
                Some("replacement-refresh")
            );
            assert_eq!(
                actual["storage"]["future"]["keep"].as_bool(),
                Some(true)
            );
            assert_eq!(
                actual["storage"]["future"]
                    .as_mapping()
                    .expect("preserve YAML mapping")
                    .get(&serde_yaml::Value::from(7)),
                Some(&serde_yaml::Value::from("numeric key"))
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_save_does_not_replace_existing_config() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive"}}"#,
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("demo").expect("load record");
        let id = record.record_id().expect("record ID").as_ref();
        std::fs::write(&path, "invalid sentinel-secret")
            .expect("invalidate config");
        let error = repository
            .save_update(id, renewed_config(1, "replacement-access"))
            .await
            .expect_err("save fails");
        assert!(!format!("{error:?} {error}").contains("sentinel-secret"));
        assert_eq!(
            std::fs::read_to_string(path).expect("read original"),
            "invalid sentinel-secret"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_older_save_cannot_overwrite_newer_credentials() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive"}}"#,
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("demo").expect("load record");
        let id = record.record_id().expect("record ID").as_ref();
        let active = repository.record(id).expect("active record");
        let new_save = {
            let writer = active.saved.lock().expect("hold writes");
            let mut old_save = Box::pin(
                repository.save_update(id, renewed_config(1, "older-access")),
            );
            let mut new_save = Box::pin(
                repository
                    .save_update(id, renewed_config(2, "replacement-access")),
            );
            assert!(futures::poll!(&mut old_save).is_pending());
            assert!(futures::poll!(&mut new_save).is_pending());
            drop(old_save);
            drop(writer);
            new_save
        };
        new_save.await.expect("newest save succeeds");
        repository
            .save_update(id, renewed_config(1, "stale-access"))
            .await
            .expect("stale save is superseded");
        let actual: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(path).expect("read replacement"),
        )
        .expect("json");
        assert_eq!(actual["storage"]["access_token"], "replacement-access");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn record_ids_are_scoped_to_the_repository_and_keep_the_selected_file()
     {
        let first = TempDir::new().expect("first directory");
        let second = TempDir::new().expect("second directory");
        let original = r#"{"path":"/mnt/demo","storage":{"type":"onedrive"}}"#;
        let first_path = first.path().join("demo.json");
        let second_path = second.path().join("demo.json");
        std::fs::write(&first_path, original).expect("first config");
        std::fs::write(&second_path, original).expect("second config");
        let first_repo = ConfigDir::new(first.path().to_path_buf());
        let second_repo = ConfigDir::new(second.path().to_path_buf());
        let first_record = first_repo.find("demo").expect("first record");
        let second_record = second_repo.find("demo").expect("second record");
        let id = first_record.record_id().expect("first record ID").as_ref();
        assert!(second_record.record_id().is_some());
        assert!(
            second_repo
                .save_update(id, renewed_config(1, "wrong-file"))
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(&first_path)
                .expect("first remains untouched"),
            original
        );
        assert_eq!(
            std::fs::read_to_string(&second_path)
                .expect("second remains untouched"),
            original
        );

        assert!(first_repo.find("demo").is_err());
        std::fs::write(first.path().join("demo.toml"), "")
            .expect("duplicate name");
        assert!(first_repo.find("demo").is_err());
        let mut update = renewed_config(2, "right-file");
        update.fields.retain(|field| {
            matches!(
                field.path,
                ["access_token"] | ["refresh_token"] | ["expires_at"]
            )
        });
        first_repo
            .clone()
            .save_update(id, update)
            .await
            .expect("already selected record remains usable");
        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&first_path).expect("read saved record"),
        )
        .expect("json");
        assert_eq!(saved["storage"]["access_token"], "right-file");
        drop(first_record);
        std::fs::remove_file(first.path().join("demo.toml"))
            .expect("remove duplicate");
        let independent = first_repo.find("demo").expect("independent load");

        first_repo
            .save_update(
                independent.record_id().expect("independent ID").as_ref(),
                renewed_config(1, "independent-access"),
            )
            .await
            .expect("generations are scoped to each load, not the path");
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(first_path).expect("read independent save"),
        )
        .expect("json");
        assert_eq!(saved["storage"]["access_token"], "independent-access");
    }
}
