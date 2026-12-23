use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{Read, Write};

use serde_json::value::RawValue;

use super::super::binding::{self, FileId};
use super::{
    ConfigFile, ConfigFileContent, ConfigFormat, file_identity,
    open_config_file::{
        ConfigFileSecurity, confirm_durability, open_config_file,
        replace_config_file,
    },
};
use crate::domain::{
    ConfigUpdate, ConfigUpdateError, CredentialEdit, CredentialUpdate,
    DriverUpdate, StorageUpdate,
};

impl ConfigFile {
    pub fn patch(&self, update: ConfigUpdate) -> Result<(), ConfigUpdateError> {
        let mut guard = binding::transaction(&self.target)
            .map_err(|_| ConfigUpdateError::Failed)?;
        self.patch_guarded(&mut guard, |_, _| Ok(update), |_, _| {})
    }

    pub fn document(
        &self,
    ) -> Result<(std::fs::File, String), ConfigUpdateError> {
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
        let mut source = open_config_file(&self.target, owners, true)
            .map_err(|_| ConfigUpdateError::Failed)?;
        let mut contents = String::new();
        source
            .read_to_string(&mut contents)
            .map_err(|_| ConfigUpdateError::Failed)?;
        Ok((source, contents))
    }

    pub fn storage_revision(
        &self,
        contents: &str,
    ) -> Result<serde_json::Value, ConfigUpdateError> {
        let document: serde_json::Value = self
            .format
            .deserialize(contents)
            .map_err(|_| ConfigUpdateError::Failed)?;
        document
            .get("storage")
            .cloned()
            .ok_or(ConfigUpdateError::Failed)
    }

    pub fn config(
        &self,
        contents: &str,
    ) -> Result<crate::domain::Config, ConfigUpdateError> {
        let content: ConfigFileContent = self
            .format
            .deserialize(contents)
            .map_err(|_| ConfigUpdateError::Failed)?;
        let name = self
            .entry
            .file_stem()
            .and_then(|name| name.to_str())
            .ok_or(ConfigUpdateError::Failed)?;
        Ok(crate::domain::Config {
            mount: crate::domain::MountConfig {
                name: name.to_owned(),
                path: content.path,
                storage: content.storage,
            },
            driver: content.driver,
        })
    }

    pub fn patch_guarded(
        &self,
        guard: &mut std::fs::File,
        prepare: impl FnOnce(
            &str,
            FileId,
        ) -> Result<ConfigUpdate, ConfigUpdateError>,
        applied: impl FnOnce(&str, FileId),
    ) -> Result<(), ConfigUpdateError> {
        let (source, contents) = self.document()?;
        let identity =
            file_identity(&source).map_err(|_| ConfigUpdateError::Failed)?;
        let anchor = binding::anchor(guard, identity)
            .map_err(|_| ConfigUpdateError::Failed)?;
        let update = prepare(&contents, anchor)?;
        let directory =
            self.target.parent().ok_or(ConfigUpdateError::Failed)?;
        let security = ConfigFileSecurity::from_open_file(source)
            .map_err(|_| ConfigUpdateError::Failed)?;
        let replacement = patch_document(self.format, &contents, update)?;
        validate_replacement(self.format, &contents, &replacement)?;
        let mut temporary = security
            .create_staging_file(directory)
            .map_err(|_| ConfigUpdateError::Failed)?;
        temporary
            .write_all(replacement.as_bytes())
            .map_err(|_| ConfigUpdateError::Failed)?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|_| ConfigUpdateError::Failed)?;
        let latest = file_identity(temporary.as_file())
            .map_err(|_| ConfigUpdateError::Failed)?;
        let result = replace_config_file(temporary, &self.target, directory);
        if matches!(
            result,
            Ok(()) | Err(ConfigUpdateError::DurabilityUnconfirmed)
        ) {
            applied(&replacement, latest);
            if binding::record(guard, anchor, latest).is_err() {
                return Err(ConfigUpdateError::DurabilityUnconfirmed);
            }
        }
        if result == Err(ConfigUpdateError::DurabilityUnconfirmed)
            && self.document().is_ok_and(|(current_file, current)| {
                file_identity(&current_file).ok() == Some(latest)
                    && current == replacement
            })
            && confirm_durability(&self.target, directory).is_ok()
        {
            Ok(())
        } else {
            result
        }
    }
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
    if format.deserialize::<ConfigFileContent>(original).is_ok()
        && format
            .deserialize::<ConfigFileContent>(replacement)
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
        if let Some(value) = value {
            if let Self::Json(node) = self {
                node.object_mut()?
                    .0
                    .insert(Cow::Borrowed(key), JsonNode::Edited(value));
                return Ok(());
            }
            return self.replace(key, value);
        }
        match self {
            Self::Json(node) => {
                node.object_mut()?.0.remove(key);
            }
            Self::Toml(node) => {
                node.as_table_like_mut()
                    .ok_or(ConfigUpdateError::Failed)?
                    .remove(key);
            }
            Self::Yaml(node) => {
                node.as_mapping_mut()
                    .ok_or(ConfigUpdateError::Failed)?
                    .remove(key);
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
    use super::super::tests::renewed_config;
    use super::*;
    use crate::{ConfigRepository, config_repositories::ConfigDir};
    use tempfile::TempDir;

    #[test]
    fn journal_failure_reports_applied_replacement() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive","access_token":"old"}}"#,
        )
        .expect("write config");
        let file = ConfigFile::resolve(path.clone()).expect("resolve");
        let journal = directory.path().join("read-only-journal");
        std::fs::write(&journal, b"").expect("create journal");
        let mut guard =
            std::fs::File::open(journal).expect("open read-only journal");
        let applied = std::cell::Cell::new(false);

        let result = file.patch_guarded(
            &mut guard,
            |_, _| Ok(renewed_config("new")),
            |_, _| applied.set(true),
        );

        assert_eq!(result, Err(ConfigUpdateError::DurabilityUnconfirmed));
        assert!(applied.get());
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).expect("read"))
                .expect("json");
        assert_eq!(saved["storage"]["access_token"], "new");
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
