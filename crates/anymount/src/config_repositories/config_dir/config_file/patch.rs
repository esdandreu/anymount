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
use crate::domain::{
    ConfigUpdate, ConfigUpdateError, CredentialEdit, CredentialUpdate,
    DriverUpdate, StorageUpdate,
};

impl ConfigFile {
    pub fn patch(&self, update: ConfigUpdate) -> Result<(), ConfigUpdateError> {
        // Do not follow an alias that changed after resolution.
        if self.entry.canonicalize().map_err(|_| ConfigUpdateError)?
            != self.target
        {
            return Err(ConfigUpdateError);
        }
        let repository = self.entry.parent().ok_or(ConfigUpdateError)?;
        let directory = self.target.parent().ok_or(ConfigUpdateError)?;
        let owners: &[&std::path::Path] = if directory == repository {
            &[repository]
        } else {
            &[repository, directory]
        };
        let contents =
            self.contents(owners, true).map_err(|_| ConfigUpdateError)?;
        let replacement = patch_document(self.format, &contents, update)?;
        #[cfg(unix)]
        let mut temporary = tempfile::NamedTempFile::new_in(directory)
            .map_err(|_| ConfigUpdateError)?;
        #[cfg(windows)]
        let mut temporary = secure_windows_temp(&self.target, directory)
            .map_err(|_| ConfigUpdateError)?;
        temporary
            .write_all(replacement.as_bytes())
            .map_err(|_| ConfigUpdateError)?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|_| ConfigUpdateError)?;
        #[cfg(unix)]
        let parent =
            std::fs::File::open(directory).map_err(|_| ConfigUpdateError)?;
        temporary
            .persist(&self.target)
            .map_err(|_| ConfigUpdateError)?;
        #[cfg(unix)]
        sync_directory(&parent).map_err(|_| ConfigUpdateError)?;
        Ok(())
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

fn patch_document(
    format: ConfigFormat,
    contents: &str,
    update: ConfigUpdate,
) -> Result<String, ConfigUpdateError> {
    match format {
        ConfigFormat::Json => {
            let mut document: serde_json::Value =
                serde_json::from_str(contents)
                    .map_err(|_| ConfigUpdateError)?;
            ConfigNode::Json(&mut document).apply(update)?;
            serde_json::to_string_pretty(&document)
                .map_err(|_| ConfigUpdateError)
        }
        ConfigFormat::Toml => {
            let mut document: toml::Value =
                toml::from_str(contents).map_err(|_| ConfigUpdateError)?;
            ConfigNode::Toml(&mut document).apply(update)?;
            toml::to_string_pretty(&document).map_err(|_| ConfigUpdateError)
        }
        ConfigFormat::Yaml => {
            let mut document: serde_yaml::Value =
                serde_yaml::from_str(contents)
                    .map_err(|_| ConfigUpdateError)?;
            ConfigNode::Yaml(&mut document).apply(update)?;
            serde_yaml::to_string(&document).map_err(|_| ConfigUpdateError)
        }
    }
}

enum ConfigNode<'a> {
    Json(&'a mut serde_json::Value),
    Toml(&'a mut toml::Value),
    Yaml(&'a mut serde_yaml::Value),
}

impl ConfigNode<'_> {
    fn apply(&mut self, update: ConfigUpdate) -> Result<(), ConfigUpdateError> {
        let ConfigUpdate { mount, driver } = update;
        if mount.path.is_none() && mount.storage.is_none() && driver.is_none() {
            return Err(ConfigUpdateError);
        }
        if let Some(path) = mount.path {
            self.replace("path", path)?;
        }
        match driver {
            Some(DriverUpdate::Set(driver)) => {
                self.replace("driver", driver)?
            }
            Some(DriverUpdate::Clear) => self.edit(&["driver"], None)?,
            None => {}
        }
        match mount.storage {
            Some(StorageUpdate::Replace(storage)) => {
                self.replace("storage", storage)
            }
            Some(StorageUpdate::Credentials(update)) => self
                .child("storage", false)?
                .ok_or(ConfigUpdateError)?
                .apply_credentials(update),
            None => Ok(()),
        }
    }

    fn replace(
        &mut self,
        key: &str,
        value: impl serde::Serialize,
    ) -> Result<(), ConfigUpdateError> {
        match self {
            Self::Json(node) => {
                let map = node.as_object_mut().ok_or(ConfigUpdateError)?;
                let value = serde_json::to_value(value)
                    .map_err(|_| ConfigUpdateError)?;
                map.insert(key.into(), value);
            }
            Self::Toml(node) => {
                let map = node.as_table_mut().ok_or(ConfigUpdateError)?;
                let value = toml::Value::try_from(value)
                    .map_err(|_| ConfigUpdateError)?;
                map.insert(key.into(), value);
            }
            Self::Yaml(node) => {
                let map = node.as_mapping_mut().ok_or(ConfigUpdateError)?;
                let value = serde_yaml::to_value(value)
                    .map_err(|_| ConfigUpdateError)?;
                map.insert(key.into(), value);
            }
        }
        Ok(())
    }

    fn apply_credentials(
        &mut self,
        update: CredentialUpdate,
    ) -> Result<(), ConfigUpdateError> {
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
            return Err(ConfigUpdateError);
        }
        for CredentialEdit { path, value } in update.fields {
            if path.is_empty() || path[0] == "type" {
                return Err(ConfigUpdateError);
            }
            self.edit(path, value)?;
        }
        Ok(())
    }

    fn edit(
        &mut self,
        path: &[&str],
        value: Option<serde_json::Value>,
    ) -> Result<(), ConfigUpdateError> {
        let (&key, tail) = path.split_first().ok_or(ConfigUpdateError)?;
        if !tail.is_empty() {
            if let Some(mut child) = self.child(key, value.is_some())? {
                child.edit(tail, value)?;
            }
            return Ok(());
        }
        match self {
            Self::Json(node) => {
                let map = node.as_object_mut().ok_or(ConfigUpdateError)?;
                if let Some(value) = value {
                    map.insert(key.into(), value);
                } else {
                    map.remove(key);
                }
            }
            Self::Toml(node) => {
                let map = node.as_table_mut().ok_or(ConfigUpdateError)?;
                if let Some(value) = value {
                    map.insert(
                        key.into(),
                        toml::Value::try_from(value)
                            .map_err(|_| ConfigUpdateError)?,
                    );
                } else {
                    map.remove(key);
                }
            }
            Self::Yaml(node) => {
                let map = node.as_mapping_mut().ok_or(ConfigUpdateError)?;
                if let Some(value) = value {
                    map.insert(
                        key.into(),
                        serde_yaml::to_value(value)
                            .map_err(|_| ConfigUpdateError)?,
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
    ) -> Result<Option<ConfigNode<'_>>, ConfigUpdateError> {
        match self {
            Self::Json(node) => {
                let map = node.as_object_mut().ok_or(ConfigUpdateError)?;
                if create {
                    let child =
                        map.entry(key).or_insert(serde_json::Value::Null);
                    if child.is_null() {
                        *child = serde_json::Value::Object(Default::default());
                    }
                    Ok(Some(ConfigNode::Json(child)))
                } else {
                    Ok(map
                        .get_mut(key)
                        .filter(|child| !child.is_null())
                        .map(ConfigNode::Json))
                }
            }
            Self::Toml(node) => {
                let map = node.as_table_mut().ok_or(ConfigUpdateError)?;
                let child = if create {
                    Some(map.entry(key).or_insert_with(|| {
                        toml::Value::Table(Default::default())
                    }))
                } else {
                    map.get_mut(key)
                };
                Ok(child.map(ConfigNode::Toml))
            }
            Self::Yaml(node) => {
                let map = node.as_mapping_mut().ok_or(ConfigUpdateError)?;
                if create {
                    let child = map
                        .entry(key.into())
                        .or_insert(serde_yaml::Value::Null);
                    if child.is_null() {
                        *child = serde_yaml::Value::Mapping(Default::default());
                    }
                    Ok(Some(ConfigNode::Yaml(child)))
                } else {
                    Ok(map
                        .get_mut(key)
                        .filter(|child| !child.is_null())
                        .map(ConfigNode::Yaml))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigRepository, config_repositories::ConfigDir};
    use tempfile::TempDir;

    fn renewed_config(access_token: &str) -> ConfigUpdate {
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
                path: &["client_id"],
                value: None,
            },
            CredentialEdit {
                path: &["binding", "legacy"],
                value: None,
            },
        ];
        CredentialUpdate {
            generation: 1,
            storage_type: "onedrive",
            fields,
        }
        .into()
    }

    #[test]
    fn json_null_is_distinct_from_explicit_removal() {
        let original =
            r#"{"storage":{"type":"test","keep":"old","remove":"old"}}"#;
        let replacement = patch_document(
            ConfigFormat::Json,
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
            }
            .into(),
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
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0"}}"#,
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
        repository
            .update("demo", renewed_config("replacement-access"))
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
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0"}}"#,
        )
        .expect("write inheriting config");
        let sibling = directory.path().join("sibling.txt");
        std::fs::write(&sibling, "").expect("write inheriting sibling");
        let expected = windows_dacl(&path);
        assert!(!expected.0);
        assert_eq!(windows_dacl(&sibling), expected);

        let repository = ConfigDir::new(directory.path().to_path_buf());
        repository
            .update("demo", renewed_config("replacement-access"))
            .await
            .expect("save credentials");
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

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_ambiguous_names() {
        let directory = TempDir::new().expect("temporary directory");
        let json_path = directory.path().join("demo.json");
        let toml_path = directory.path().join("demo.toml");
        let json = r#"{"path":"/mnt/json","storage":{"type":"onedrive","access_token":"original"}}"#;
        let toml = "path = '/mnt/toml'\n[storage]\ntype = 'onedrive'\naccess_token = 'original'\n";
        std::fs::write(&json_path, json).expect("write json");
        std::fs::write(&toml_path, toml).expect("write toml");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        assert!(
            repository
                .update("demo", renewed_config("uncommitted"))
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(json_path).expect("read JSON"),
            json
        );
        assert_eq!(
            std::fs::read_to_string(toml_path).expect("read TOML"),
            toml
        );
        assert!(repository.list().next().is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_missing_and_path_traversal_names() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        let original = r#"{"path":"/mnt/demo","storage":{"type":"onedrive","access_token":"original"}}"#;
        std::fs::write(&path, original).expect("write config");
        let subdirectory = directory.path().join("profiles");
        std::fs::create_dir(&subdirectory).expect("create repository");
        let repository = ConfigDir::new(subdirectory);
        for name in ["missing", "../demo"] {
            assert!(
                repository
                    .update(name, renewed_config("uncommitted"))
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            std::fs::read_to_string(path).expect("read config"),
            original
        );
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
                "root": "keep-root", "endpoint": "https://graph.microsoft.com/v1.0", "client_id": "obsolete",
                "binding": {"client_id": "old", "legacy": "remove", "future": "keep-binding-field"},
                "future": {"keep": true}}
        });
        std::fs::write(&path, serde_json::to_vec(&original).expect("encode"))
            .expect("write config");
        let repository: &dyn ConfigRepository =
            &ConfigDir::new(directory.path().to_path_buf());
        repository
            .update("demo", renewed_config("replacement-access"))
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
        assert_eq!(actual["storage"]["binding"]["client_id"], "old");
        assert!(actual["storage"]["binding"].get("legacy").is_none());
        assert_eq!(
            actual["storage"]["binding"]["future"],
            "keep-binding-field"
        );
        assert!(actual["storage"].get("client_id").is_none());
        assert_eq!(actual["storage"]["refresh_token"], "replacement-refresh");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_hard_linked_configurations() {
        let directory = TempDir::new().expect("directory");
        let original = directory.path().join("demo.json");
        let alias = directory.path().join("alias.json");
        let config = r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0","refresh_token":"original"}}"#;
        std::fs::write(&original, config).expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        std::fs::hard_link(&original, &alias).expect("hard link");
        assert!(
            repository
                .update("demo", renewed_config("uncommitted"))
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
    async fn updates_toml_path_and_credentials_preserving_driver_and_unknown_fields()
     {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.toml");
        std::fs::write(
            &path,
            "path = '/mnt/demo'
label = 'untouched'
written_at = 2025-01-20T06:00:00Z
[storage]
type = 'onedrive'
root = '/'
endpoint = 'https://graph.microsoft.com/v1.0'
access_token = 'old'
[storage.future]
keep = true
[driver]
type = 'host-extension'
cache = 9
",
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let mut update = renewed_config("replacement-access");
        update.mount.path = Some("/mnt/new".into());
        repository
            .update("demo", update)
            .await
            .expect("update config");
        let actual: toml::Value = toml::from_str(
            &std::fs::read_to_string(path).expect("read replacement"),
        )
        .expect("toml format retained");
        assert_eq!(actual["path"].as_str(), Some("/mnt/new"));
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
            std::fs::write(
                &path,
                "path: /mnt/demo
label: untouched
storage:
  type: onedrive
  root: /
  endpoint: https://graph.microsoft.com/v1.0
  access_token: old
  future: {keep: true, 7: 'numeric key'}
driver:
  type: host-extension
  cache: 9
",
            )
            .expect("write config");
            let repository = ConfigDir::new(directory.path().to_path_buf());
            repository
                .update("demo", renewed_config("replacement-access"))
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
    async fn setting_path_alone_preserves_credentials_and_unknown_fields() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.yaml");
        std::fs::write(
            &path,
            "path: /mnt/demo\nstorage:\n  type: onedrive\n  refresh_token: original\n  extra: {7: retained}\n",
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let mut update = ConfigUpdate::default();
        update.mount.path = Some("/mnt/résumé".into());
        repository
            .update("demo", update)
            .await
            .expect("update path");
        let actual: serde_yaml::Value =
            serde_yaml::from_slice(&std::fs::read(path).expect("read config"))
                .expect("YAML");
        assert_eq!(actual["path"], "/mnt/résumé");
        assert_eq!(actual["storage"]["refresh_token"], "original");
        assert_eq!(
            actual["storage"]["extra"][serde_yaml::Value::from(7)],
            "retained"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn replaces_storage_and_sets_or_clears_the_driver() {
        use crate::test_utils::mocks::{EmptyStorageConfig, NoOpDriverConfig};

        let original_json = r#"{"path":"/mnt/demo","label":"retained","driver":{"type":"old-driver","setting":"old-setting"},"storage":{"type":"onedrive","access_token":"old-token"}}"#;
        let original_toml = "path = '/mnt/demo'\nlabel = 'retained'\n[driver]\ntype = 'old-driver'\nsetting = 'old-setting'\n[storage]\ntype = 'onedrive'\naccess_token = 'old-token'\n";
        for (extension, original) in [
            ("json", original_json),
            ("toml", original_toml),
            ("yaml", original_json),
        ] {
            let directory = TempDir::new().expect("temporary directory");
            let path = directory.path().join(format!("demo.{extension}"));
            std::fs::write(&path, original).expect("write config");
            let repository = ConfigDir::new(directory.path().to_path_buf());
            let mut update = ConfigUpdate::default();
            update.mount.storage =
                Some(StorageUpdate::Replace(Box::new(EmptyStorageConfig)));
            update.driver = Some(DriverUpdate::Set(Box::new(NoOpDriverConfig)));
            repository
                .update("demo", update)
                .await
                .expect("replace storage and driver");

            let config =
                repository.find("demo").expect("read replaced settings");
            assert_eq!(config.mount.name, "demo");
            assert_eq!(config.mount.path, std::path::Path::new("/mnt/demo"));
            assert_eq!(
                config.mount.storage.kind(),
                std::any::type_name::<EmptyStorageConfig>()
            );
            assert_eq!(
                config.driver.expect("configured driver").kind(),
                std::any::type_name::<NoOpDriverConfig>()
            );

            let format = ConfigFormat::from_path(&path).expect("file format");
            let read_document = || {
                format
                    .deserialize::<serde_json::Value>(
                        &std::fs::read_to_string(&path).expect("read file"),
                    )
                    .expect("parse updated file")
            };
            assert_eq!(
                read_document()["driver"],
                serde_json::json!({"type": "no-op"})
            );

            let update = ConfigUpdate {
                driver: Some(DriverUpdate::Clear),
                ..ConfigUpdate::default()
            };
            repository
                .update("demo", update)
                .await
                .expect("clear driver");

            let actual = read_document();
            assert!(actual.get("driver").is_none());
            assert_eq!(actual["storage"], serde_json::json!({"type": "empty"}));
            assert_eq!(actual["label"], "retained");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_empty_update_without_rewriting_the_file() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.toml");
        let original = "# retain this comment\npath = '/mnt/demo'\n[storage]\ntype = 'onedrive'\n";
        std::fs::write(&path, original).expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());

        assert!(
            repository
                .update("demo", ConfigUpdate::default())
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(path).expect("read config"),
            original
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_entire_update_when_credentials_target_a_different_provider()
     {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        let original = r#"{"path":"/mnt/demo","storage":{"type":"another-provider","refresh_token":"original"}}"#;
        std::fs::write(&path, original).expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let mut update = renewed_config("uncommitted");
        update.mount.path = Some("/mnt/new".into());
        update.driver = Some(DriverUpdate::Set(Box::new(
            crate::test_utils::mocks::NoOpDriverConfig,
        )));

        assert!(repository.update("demo", update).await.is_err());
        assert_eq!(
            std::fs::read_to_string(path).expect("read config"),
            original
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_save_does_not_replace_existing_config() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        std::fs::write(&path, "invalid sentinel-secret")
            .expect("write invalid config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let error = repository
            .update("demo", renewed_config("replacement-access"))
            .await
            .expect_err("save fails");
        assert!(!format!("{error:?} {error}").contains("sentinel-secret"));
        assert_eq!(
            std::fs::read_to_string(path).expect("read original"),
            "invalid sentinel-secret"
        );
    }
}
