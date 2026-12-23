use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{Read, Write};

use serde_json::value::RawValue;
#[cfg(windows)]
use windows::Win32::{
    Foundation::{BOOL, HANDLE, HLOCAL, LocalFree},
    Security::{
        ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, EqualSid, GROUP_SECURITY_INFORMATION,
        GetAclInformation, GetSecurityDescriptorControl,
        GetSecurityDescriptorSacl, LABEL_SECURITY_INFORMATION,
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
        if self
            .entry
            .canonicalize()
            .map_err(|_| ConfigUpdateError::Failed)?
            != self.target
        {
            return Err(ConfigUpdateError::Failed);
        }
        let repository =
            self.entry.parent().ok_or(ConfigUpdateError::Failed)?;
        let directory =
            self.target.parent().ok_or(ConfigUpdateError::Failed)?;
        let owners: &[&std::path::Path] = if directory == repository {
            &[repository]
        } else {
            &[repository, directory]
        };
        let mut source = super::open_config_file(&self.target, owners, true)
            .map_err(|_| ConfigUpdateError::Failed)?;
        let mut contents = String::new();
        source
            .read_to_string(&mut contents)
            .map_err(|_| ConfigUpdateError::Failed)?;
        let replacement = patch_document(self.format, &contents, update)?;
        validate_replacement(self.format, &contents, &replacement)?;
        #[cfg(unix)]
        let mut temporary = secure_unix_temp(&source, directory)
            .map_err(|_| ConfigUpdateError::Failed)?;
        #[cfg(windows)]
        let mut temporary = secure_windows_temp(&source, directory)
            .map_err(|_| ConfigUpdateError::Failed)?;
        drop(source);
        temporary
            .write_all(replacement.as_bytes())
            .map_err(|_| ConfigUpdateError::Failed)?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|_| ConfigUpdateError::Failed)?;
        #[cfg(unix)]
        let parent = std::fs::File::open(directory)
            .map_err(|_| ConfigUpdateError::Failed)?;
        persist_update(temporary, &self.target, || {
            #[cfg(unix)]
            sync_directory(&parent)?;
            Ok(())
        })
    }
}

#[cfg(unix)]
fn secure_unix_temp(
    source: &std::fs::File,
    directory: &std::path::Path,
) -> std::io::Result<tempfile::NamedTempFile> {
    use std::os::unix::fs::MetadataExt;

    let source_uid = source.metadata()?.uid();
    let temporary = tempfile::NamedTempFile::new_in(directory)?;
    require_matching_owner(source_uid, temporary.as_file().metadata()?.uid())?;
    Ok(temporary)
}

#[cfg(unix)]
fn require_matching_owner(
    source_uid: u32,
    temporary_uid: u32,
) -> std::io::Result<()> {
    if source_uid != temporary_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "replacement would change configuration file ownership",
        ));
    }
    Ok(())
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

fn persist_update(
    temporary: tempfile::NamedTempFile,
    target: &std::path::Path,
    sync: impl FnOnce() -> std::io::Result<()>,
) -> Result<(), ConfigUpdateError> {
    publish_replacement(temporary, target)
        .map_err(|_| ConfigUpdateError::Failed)?;
    sync().map_err(|_| ConfigUpdateError::DurabilityUnconfirmed)
}

fn publish_replacement(
    temporary: tempfile::NamedTempFile,
    target: &std::path::Path,
) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // Windows persistence must reopen the staging path to set attributes.
        temporary
            .into_temp_path()
            .persist(target)
            .map_err(|error| error.error)
    }
    #[cfg(unix)]
    {
        temporary
            .persist(target)
            .map(drop)
            .map_err(|error| error.error)
    }
}

#[cfg(windows)]
#[derive(Default)]
struct WindowsFileSecurity {
    descriptor: PSECURITY_DESCRIPTOR,
    owner: PSID,
    group: PSID,
    dacl: *mut ACL,
    labels: *mut ACL,
}

#[cfg(windows)]
impl WindowsFileSecurity {
    #[cfg(test)]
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
                    | GROUP_SECURITY_INFORMATION
                    | LABEL_SECURITY_INFORMATION,
                Some(&mut security.owner),
                Some(&mut security.group),
                Some(&mut security.dacl),
                None,
                Some(&mut security.descriptor),
            )
        }
        .ok()
        .map_err(std::io::Error::other)?;
        // SAFETY: The descriptor is live and the outputs are writable.
        unsafe {
            GetSecurityDescriptorSacl(
                security.descriptor,
                &mut BOOL::default(),
                &mut security.labels,
                &mut BOOL::default(),
            )
        }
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

    /// The ACL pointer must be null or refer to an ACL in this descriptor.
    unsafe fn aces(&self, acl: *const ACL) -> std::io::Result<Option<&[u8]>> {
        if acl.is_null() {
            return Ok(None);
        }
        let mut size = ACL_SIZE_INFORMATION::default();
        // SAFETY: The live descriptor owns the ACL and the output fits `size`.
        unsafe {
            GetAclInformation(
                acl,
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
                acl.cast::<u8>().add(header),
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
        // SAFETY: Both descriptors own their respective ACLs.
        unsafe {
            Ok(same_sids
                && self.is_dacl_protected()? == other.is_dacl_protected()?
                && self.aces(self.dacl)? == other.aces(other.dacl)?
                && self.aces(self.labels)?.unwrap_or_default()
                    == other.aces(other.labels)?.unwrap_or_default())
        }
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
    source: &std::fs::File,
    directory: &std::path::Path,
) -> std::io::Result<tempfile::NamedTempFile> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows::Win32::Security::SECURITY_ATTRIBUTES;
    use windows::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_SHARE_DELETE,
    };
    use windows::core::PCWSTR;

    let security = WindowsFileSecurity::read(source)?;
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
    // Creation can recompute inherited ACEs or normalize integrity labels.
    // Reject changes before writing; the rename carries this descriptor.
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
            let mut document = JsonNode::Object(
                serde_json::from_str(contents)
                    .map_err(|_| ConfigUpdateError::Failed)?,
            );
            ConfigNode::Json(&mut document).apply(update)?;
            serde_json::to_string_pretty(&document)
                .map_err(|_| ConfigUpdateError::Failed)
        }
        ConfigFormat::Toml => {
            let mut document: toml_edit::DocumentMut =
                contents.parse().map_err(|_| ConfigUpdateError::Failed)?;
            ConfigNode::Toml(document.as_item_mut()).apply(update)?;
            Ok(document.to_string())
        }
        ConfigFormat::Yaml => {
            let mut document: serde_yaml::Value =
                serde_yaml::from_str(contents)
                    .map_err(|_| ConfigUpdateError::Failed)?;
            if yaml_may_have_rounded_integer(&document) {
                return Err(ConfigUpdateError::Failed);
            }
            ConfigNode::Yaml(&mut document).apply(update)?;
            serde_yaml::to_string(&document)
                .map_err(|_| ConfigUpdateError::Failed)
        }
    }
}

fn validate_replacement(
    format: ConfigFormat,
    original: &str,
    replacement: &str,
) -> Result<(), ConfigUpdateError> {
    if format
        .deserialize::<super::ConfigFileContent>(original)
        .is_ok()
        && format
            .deserialize::<super::ConfigFileContent>(replacement)
            .is_err()
    {
        return Err(ConfigUpdateError::Failed);
    }
    Ok(())
}

// shortcut: reject ambiguous wide floats until YAML retains scalar text.
fn yaml_may_have_rounded_integer(node: &serde_yaml::Value) -> bool {
    match node {
        serde_yaml::Value::Number(value) => {
            value.as_f64().is_some_and(|value| {
                value.is_finite()
                    && (value >= u128::MAX as f64 || value <= i128::MIN as f64)
            })
        }
        serde_yaml::Value::Sequence(items) => {
            items.iter().any(yaml_may_have_rounded_integer)
        }
        serde_yaml::Value::Mapping(entries) => {
            entries.iter().any(|(key, value)| {
                yaml_may_have_rounded_integer(key)
                    || yaml_may_have_rounded_integer(value)
            })
        }
        serde_yaml::Value::Tagged(tagged) => {
            yaml_may_have_rounded_integer(&tagged.value)
        }
        _ => false,
    }
}

#[derive(serde::Deserialize)]
struct JsonString<'a>(#[serde(borrow)] Cow<'a, str>);

#[derive(Default, serde::Serialize)]
#[serde(transparent)]
struct JsonObject<'a>(BTreeMap<Cow<'a, str>, JsonNode<'a>>);

impl<'de> serde::Deserialize<'de> for JsonObject<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct ObjectVisitor;

        impl<'de> serde::de::Visitor<'de> for ObjectVisitor {
            type Value = JsonObject<'de>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut entries: A,
            ) -> Result<Self::Value, A::Error> {
                let mut fields = BTreeMap::new();
                while let Some((JsonString(key), raw)) =
                    entries.next_entry::<JsonString<'de>, &'de RawValue>()?
                {
                    if fields.insert(key, JsonNode::Raw(raw)).is_some() {
                        return Err(serde::de::Error::custom(
                            "duplicate JSON object key",
                        ));
                    }
                }
                Ok(JsonObject(fields))
            }
        }

        deserializer.deserialize_map(ObjectVisitor)
    }
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum JsonNode<'a> {
    Raw(&'a RawValue),
    Object(JsonObject<'a>),
    Edited(serde_json::Value),
}

impl<'a> JsonNode<'a> {
    fn object_mut(&mut self) -> Result<&mut JsonObject<'a>, ConfigUpdateError> {
        if let Self::Raw(raw) = self {
            *self = Self::Object(
                serde_json::from_str(raw.get())
                    .map_err(|_| ConfigUpdateError::Failed)?,
            );
        }
        if let Self::Edited(serde_json::Value::Object(fields)) = self {
            *self = Self::Object(JsonObject(
                std::mem::take(fields)
                    .into_iter()
                    .map(|(key, value)| (Cow::Owned(key), Self::Edited(value)))
                    .collect(),
            ));
        }
        match self {
            Self::Object(object) => Ok(object),
            _ => Err(ConfigUpdateError::Failed),
        }
    }

    fn is_null(&self) -> bool {
        match self {
            Self::Raw(raw) => raw.get() == "null",
            Self::Edited(value) => value.is_null(),
            Self::Object(_) => false,
        }
    }

    fn is_string(&self, expected: &str) -> bool {
        match self {
            Self::Raw(raw) => serde_json::from_str::<JsonString<'_>>(raw.get())
                .is_ok_and(|value| value.0 == expected),
            Self::Edited(value) => value.as_str() == Some(expected),
            Self::Object(_) => false,
        }
    }
}

enum ConfigNode<'a, 'json> {
    Json(&'a mut JsonNode<'json>),
    Toml(&'a mut toml_edit::Item),
    Yaml(&'a mut serde_yaml::Value),
}

impl<'json> ConfigNode<'_, 'json> {
    fn apply(&mut self, update: ConfigUpdate) -> Result<(), ConfigUpdateError> {
        let ConfigUpdate { mount, driver } = update;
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
                .ok_or(ConfigUpdateError::Failed)?
                .apply_credentials(update),
            None => Ok(()),
        }
    }

    fn replace(
        &mut self,
        key: &'static str,
        value: impl serde::Serialize,
    ) -> Result<(), ConfigUpdateError> {
        match self {
            Self::Json(node) => {
                let map = &mut node.object_mut()?.0;
                let value = serde_json::to_value(value)
                    .map_err(|_| ConfigUpdateError::Failed)?;
                map.insert(Cow::Borrowed(key), JsonNode::Edited(value));
            }
            Self::Toml(node) => {
                let map = node
                    .as_table_like_mut()
                    .ok_or(ConfigUpdateError::Failed)?;
                let value = serde::Serialize::serialize(
                    &value,
                    toml_edit::ser::ValueSerializer::new(),
                )
                .map_err(|_| ConfigUpdateError::Failed)?;
                map.insert(key, toml_edit::Item::Value(value));
            }
            Self::Yaml(node) => {
                let map =
                    node.as_mapping_mut().ok_or(ConfigUpdateError::Failed)?;
                let value = serde_yaml::to_value(value)
                    .map_err(|_| ConfigUpdateError::Failed)?;
                map.insert(key.into(), value);
            }
        }
        Ok(())
    }

    fn apply_credentials(
        &mut self,
        update: CredentialUpdate,
    ) -> Result<(), ConfigUpdateError> {
        let expected = update.storage_type;
        let matches_provider = match self {
            Self::Json(node) => node
                .object_mut()?
                .0
                .get("type")
                .is_some_and(|provider| provider.is_string(expected)),
            Self::Toml(node) => {
                node.get("type").and_then(toml_edit::Item::as_str)
                    == Some(expected)
            }
            Self::Yaml(node) => {
                node.get("type").and_then(serde_yaml::Value::as_str)
                    == Some(expected)
            }
        };
        if !matches_provider {
            return Err(ConfigUpdateError::Failed);
        }
        for CredentialEdit { path, value } in update.fields {
            if path.is_empty() || path[0] == "type" {
                return Err(ConfigUpdateError::Failed);
            }
            self.edit(path, value)?;
        }
        Ok(())
    }

    fn edit(
        &mut self,
        path: &[&'static str],
        value: Option<serde_json::Value>,
    ) -> Result<(), ConfigUpdateError> {
        let (&key, tail) =
            path.split_first().ok_or(ConfigUpdateError::Failed)?;
        if !tail.is_empty() {
            if let Some(mut child) = self.child(key, value.is_some())? {
                child.edit(tail, value)?;
            }
            return Ok(());
        }
        match self {
            Self::Json(node) => {
                let map = &mut node.object_mut()?.0;
                if let Some(value) = value {
                    map.insert(Cow::Borrowed(key), JsonNode::Edited(value));
                } else {
                    map.remove(key);
                }
            }
            Self::Toml(node) => {
                let map = node
                    .as_table_like_mut()
                    .ok_or(ConfigUpdateError::Failed)?;
                if let Some(value) = value {
                    let value = serde::Serialize::serialize(
                        &value,
                        toml_edit::ser::ValueSerializer::new(),
                    )
                    .map_err(|_| ConfigUpdateError::Failed)?;
                    map.insert(key, toml_edit::Item::Value(value));
                } else {
                    map.remove(key);
                }
            }
            Self::Yaml(node) => {
                let map =
                    node.as_mapping_mut().ok_or(ConfigUpdateError::Failed)?;
                if let Some(value) = value {
                    map.insert(
                        key.into(),
                        serde_yaml::to_value(value)
                            .map_err(|_| ConfigUpdateError::Failed)?,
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
        key: &'static str,
        create: bool,
    ) -> Result<Option<ConfigNode<'_, 'json>>, ConfigUpdateError> {
        match self {
            Self::Json(node) => {
                let map = &mut node.object_mut()?.0;
                if create {
                    let child =
                        map.entry(Cow::Borrowed(key)).or_insert_with(|| {
                            JsonNode::Object(JsonObject::default())
                        });
                    if child.is_null() {
                        *child = JsonNode::Object(JsonObject::default());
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
                let map = node
                    .as_table_like_mut()
                    .ok_or(ConfigUpdateError::Failed)?;
                let child = if create {
                    Some(map.entry(key).or_insert_with(|| {
                        toml_edit::Item::Value(
                            toml_edit::InlineTable::new().into(),
                        )
                    }))
                } else {
                    map.get_mut(key)
                };
                Ok(child.map(ConfigNode::Toml))
            }
            Self::Yaml(node) => {
                let map =
                    node.as_mapping_mut().ok_or(ConfigUpdateError::Failed)?;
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

    #[test]
    fn sync_failure_reports_visible_replacement() {
        let directory = TempDir::new().expect("temporary directory");
        let target = directory.path().join("config.toml");
        std::fs::write(&target, b"old").expect("write config");
        let mut temporary = tempfile::NamedTempFile::new_in(directory.path())
            .expect("stage replacement");
        temporary.write_all(b"new").expect("write replacement");

        let result = persist_update(temporary, &target, || {
            Err(std::io::Error::other("directory sync failed"))
        });

        assert_eq!(result, Err(ConfigUpdateError::DurabilityUnconfirmed));
        assert_eq!(std::fs::read(&target).expect("read replacement"), b"new");
    }

    #[cfg(windows)]
    #[test]
    fn publishes_replacement_with_exclusive_staging_handle() {
        use std::os::windows::fs::OpenOptionsExt;

        let directory = TempDir::new().expect("temporary directory");
        let target = directory.path().join("config.toml");
        std::fs::write(&target, b"old").expect("write config");
        let mut temporary = tempfile::Builder::new()
            .make_in(directory.path(), |path| {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .share_mode(0)
                    .open(path)
            })
            .expect("stage replacement with exclusive handle");
        temporary.write_all(b"new").expect("write replacement");

        publish_replacement(temporary, &target).expect("publish replacement");

        assert_eq!(std::fs::read(&target).expect("read replacement"), b"new");
    }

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

    #[test]
    fn json_preserves_literal_number_marker_objects() {
        let original = r#"{"storage":{"type":"one\u0064rive","binding":{"legacy":"old","keep":{"$serde_json::private::Number":"4"}},"future":[{"$serde_json::private::Number":"not a numeric token"}]}}"#;
        let replacement =
            patch_document(ConfigFormat::Json, original, renewed_config("new"))
                .expect("patch JSON credentials");
        let saved: BTreeMap<String, &RawValue> =
            serde_json::from_str(&replacement).expect("patched JSON");
        let storage: BTreeMap<String, &RawValue> =
            serde_json::from_str(saved["storage"].get())
                .expect("storage object");
        let binding: BTreeMap<String, &RawValue> =
            serde_json::from_str(storage["binding"].get())
                .expect("binding object");

        assert_eq!(
            binding["keep"].get(),
            r#"{"$serde_json::private::Number":"4"}"#
        );
        assert!(!binding.contains_key("legacy"));
        assert_eq!(
            storage["future"].get(),
            r#"[{"$serde_json::private::Number":"not a numeric token"}]"#
        );
        assert_eq!(storage["access_token"].get(), r#""new""#);
    }

    #[test]
    fn json_rejects_duplicate_keys_in_edited_objects() {
        let original =
            r#"{"storage":{"type":"onedrive","future":1,"\u0066uture":2}}"#;

        assert_eq!(
            patch_document(ConfigFormat::Json, original, renewed_config("new")),
            Err(ConfigUpdateError::Failed)
        );
    }

    #[test]
    fn toml_preserves_literal_datetime_marker_tables() {
        let original = r#"
storage = { type = 'onedrive', binding = { legacy = 'old', keep = { "$__toml_private_datetime" = '2025-01-20' } } }
[future]
"$__toml_private_datetime" = '2025-01-21'
"#;
        let replacement =
            patch_document(ConfigFormat::Toml, original, renewed_config("new"))
                .expect("patch TOML credentials");
        let saved: toml_edit::DocumentMut =
            replacement.parse().expect("patched TOML");

        assert_eq!(
            saved["future"]["$__toml_private_datetime"].as_str(),
            Some("2025-01-21")
        );
        let storage = &saved["storage"];
        let binding = &storage["binding"];
        assert_eq!(
            binding["keep"]["$__toml_private_datetime"].as_str(),
            Some("2025-01-20")
        );
        assert!(binding.get("legacy").is_none());
        assert_eq!(storage["access_token"].as_str(), Some("new"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn yaml_rejects_wide_integers_without_rewriting() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.yaml");
        let repository = ConfigDir::new(directory.path().to_path_buf());

        for wide in [
            "18446744073709551616",
            "-9223372036854775809",
            "340282366920938463463374607431768211456",
            "-170141183460469231731687303715884105729",
        ] {
            let original = format!(
                "path: /mnt/demo\nstorage:\n  type: onedrive\n  future: [{{count: {wide}}}]\n"
            );
            std::fs::write(&path, &original).expect("write config");

            assert_eq!(
                repository.update("demo", renewed_config("new")).await,
                Err(ConfigUpdateError::Failed)
            );
            assert_eq!(
                std::fs::read(&path).expect("read config"),
                original.as_bytes()
            );
        }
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
            (protected, sddl.split_off(first_ace))
        }
    }

    #[cfg(windows)]
    fn low_integrity_policy(path: &std::path::Path) -> u32 {
        use windows::Win32::Security::{
            ACE_HEADER, GetAce, IsWellKnownSid, SYSTEM_MANDATORY_LABEL_ACE,
            WinLowLabelSid,
        };

        // These winnt.h constants live in the optional SystemServices feature.
        const SYSTEM_MANDATORY_LABEL_ACE_TYPE: u8 = 0x11;
        const SYSTEM_MANDATORY_LABEL_NO_READ_UP: u32 = 0x2;

        let security =
            WindowsFileSecurity::open(path).expect("read descriptor");
        assert!(!security.labels.is_null(), "missing mandatory label ACL");
        let mut ace = std::ptr::null_mut();
        // SAFETY: The descriptor owns the ACL and any ACE returned by GetAce.
        // We check the ACE type before accessing its policy mask and SID.
        unsafe {
            GetAce(security.labels, 0, &mut ace).expect("read mandatory label");
            assert_eq!(
                (*ace.cast::<ACE_HEADER>()).AceType,
                SYSTEM_MANDATORY_LABEL_ACE_TYPE
            );
            let ace = ace.cast::<SYSTEM_MANDATORY_LABEL_ACE>();
            let policy = (*ace).Mask;
            let sid = PSID((&raw mut (*ace).SidStart).cast());
            assert!(
                IsWellKnownSid(sid, WinLowLabelSid).as_bool(),
                "not the low-integrity SID"
            );
            assert_ne!(policy & SYSTEM_MANDATORY_LABEL_NO_READ_UP, 0);
            policy
        }
    }

    #[cfg(windows)]
    fn set_protected_windows_dacl(
        path: &std::path::Path,
        rules: windows::core::PCWSTR,
    ) {
        use windows::Win32::Security::PROTECTED_DACL_SECURITY_INFORMATION;

        set_windows_acl(
            path,
            rules,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
        );
    }

    #[cfg(windows)]
    fn set_windows_acl(
        path: &std::path::Path,
        rules: windows::core::PCWSTR,
        information: windows::Win32::Security::OBJECT_SECURITY_INFORMATION,
    ) {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1, SetNamedSecurityInfoW,
            },
            GetSecurityDescriptorDacl,
        };
        use windows::core::PCWSTR;

        let wide_path: Vec<u16> =
            path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut security = WindowsFileSecurity::default();
        // SAFETY: The string is terminated, and `security` owns the output
        // descriptor and its ACL through SetNamedSecurityInfoW.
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
            let mut acl = std::ptr::null_mut();
            let (dacl, sacl) = if information == LABEL_SECURITY_INFORMATION {
                GetSecurityDescriptorSacl(
                    security.descriptor,
                    &mut present,
                    &mut acl,
                    &mut defaulted,
                )
                .expect("get test SACL");
                (None, Some(acl.cast_const()))
            } else {
                GetSecurityDescriptorDacl(
                    security.descriptor,
                    &mut present,
                    &mut acl,
                    &mut defaulted,
                )
                .expect("get test DACL");
                (Some(acl.cast_const()), None)
            };
            assert!(present.as_bool() && !acl.is_null());
            SetNamedSecurityInfoW(
                PCWSTR(wide_path.as_ptr()),
                SE_FILE_OBJECT,
                information,
                PSID::default(),
                PSID::default(),
                dacl,
                sacl,
            )
            .ok()
            .expect("set test ACL");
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
        let source = std::fs::File::open(&path).expect("open source");
        let temporary = secure_windows_temp(&source, directory.path())
            .expect("secure temp");
        drop(source);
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
    async fn save_does_not_weaken_windows_integrity_label() {
        use windows::core::w;

        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        let original = r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0"}}"#;
        std::fs::write(&path, original).expect("write config");
        set_windows_acl(
            &path,
            w!("S:(ML;;NR;;;LW)"),
            LABEL_SECURITY_INFORMATION,
        );
        let policy = low_integrity_policy(&path);

        let repository = ConfigDir::new(directory.path().to_path_buf());
        let result = repository
            .update("demo", renewed_config("replacement-access"))
            .await;
        let saved = std::fs::read_to_string(&path).expect("read saved config");
        match result {
            Ok(()) => {
                let saved: serde_json::Value =
                    serde_json::from_str(&saved).expect("json");
                assert_eq!(
                    saved["storage"]["access_token"],
                    "replacement-access"
                );
            }
            Err(ConfigUpdateError::Failed) => assert_eq!(saved, original),
            Err(error) => panic!("unexpected update error: {error}"),
        }
        assert_eq!(low_integrity_policy(&path), policy);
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

    #[cfg(unix)]
    #[test]
    fn rejects_replacement_owned_by_a_different_user() {
        let error = require_matching_owner(1000, 1001)
            .expect_err("replacement would change ownership");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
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

        let empty_credentials = CredentialUpdate {
            generation: 1,
            storage_type: "onedrive",
            fields: Vec::new(),
        };
        for update in [ConfigUpdate::default(), empty_credentials.into()] {
            assert_eq!(
                repository.update("demo", update).await,
                Err(ConfigUpdateError::Failed)
            );
            assert_eq!(
                std::fs::read(&path).expect("read config"),
                original.as_bytes()
            );
        }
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
    async fn rejects_entire_update_when_a_credential_has_the_wrong_type() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        let original = br#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0","refresh_token":"original"}}"#;
        std::fs::write(&path, original).expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let mut update: ConfigUpdate = CredentialUpdate {
            generation: 1,
            storage_type: "onedrive",
            fields: vec![CredentialEdit {
                path: &["refresh_token"],
                value: Some(true.into()),
            }],
        }
        .into();
        update.mount.path = Some("/mnt/new".into());

        let error = repository
            .update("demo", update)
            .await
            .expect_err("reject invalid credential type");
        assert!(matches!(error, ConfigUpdateError::Failed));
        assert_eq!(std::fs::read(path).expect("read config"), original);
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
