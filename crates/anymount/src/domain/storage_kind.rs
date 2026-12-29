use serde::{
    Deserialize, Deserializer, Serialize,
    de::{
        self, DeserializeOwned, DeserializeSeed, IntoDeserializer, MapAccess,
        Visitor,
        value::{MapAccessDeserializer, MapDeserializer},
    },
};
use serde_tagged::de::{SeedFactory, internal};
use std::{fmt, marker::PhantomData};

use super::StorageConfig;

/// Describes a required, non-secret provider setup input.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StorageField {
    /// A text value stored under its configuration key.
    Text {
        key: &'static str,
        label: &'static str,
    },
    /// A directory source stored under its configuration key.
    ///
    /// Browser hosts persist directory handles separately from the settings.
    Directory {
        key: &'static str,
        label: &'static str,
    },
}

/// Links a concrete config to discovery and tagged deserialization.
#[derive(Debug, Serialize)]
pub struct StorageKind {
    kind: &'static str,
    fields: Option<&'static [StorageField]>,
    #[serde(skip)]
    decode: for<'de> fn(
        &mut dyn erased_serde::Deserializer<'de>,
    )
        -> Result<Box<dyn StorageConfig>, erased_serde::Error>,
}

impl StorageKind {
    /// Creates a registration to submit through `inventory`.
    ///
    /// Pass `None` to omit the provider from discovery, or `Some(&[])` when
    /// it needs no setup inputs.
    pub const fn new<T: StorageConfig + DeserializeOwned + 'static>(
        kind: &'static str,
        fields: Option<&'static [StorageField]>,
    ) -> Self {
        Self {
            kind,
            fields,
            decode: |deserializer| {
                erased_serde::deserialize::<T>(deserializer)
                    .map(|config| Box::new(config) as Box<dyn StorageConfig>)
            },
        }
    }

    /// Returns all registered storage kinds in unspecified order.
    pub fn list() -> Vec<&'static Self> {
        inventory::iter::<Self>.into_iter().collect()
    }

    /// Returns the kind used to decode this config.
    pub fn kind(&self) -> &'static str {
        self.kind
    }

    /// Returns the provider's public setup schema, if any.
    pub fn fields(&self) -> Option<&'static [StorageField]> {
        self.fields
    }
}

inventory::collect!(StorageKind);

/// Registers a storage config with its kind and public setup fields.
///
/// Defines `REGISTRATION` on the config type. Return
/// `Self::REGISTRATION.kind()` from its `StorageConfig::kind()` implementation.
/// Pass `None` for fields to omit the kind from discovery, or `Some(&[])`
/// if it needs no setup inputs.
#[macro_export]
macro_rules! register_storage_kind {
    ($config:ty, $kind:expr, $fields:expr $(,)?) => {
        impl $config {
            const REGISTRATION: $crate::domain::StorageKind =
                $crate::domain::StorageKind::new::<Self>($kind, $fields);
        }

        $crate::domain::__submit_storage_kind! {
            <$config>::REGISTRATION
        }
    };
}

impl<'de> DeserializeSeed<'de> for &StorageKind {
    type Value = Box<dyn StorageConfig>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        let mut erased = <dyn erased_serde::Deserializer>::erase(deserializer);
        (self.decode)(&mut erased).map_err(de::Error::custom)
    }
}

struct StorageConfigVisitor;

impl<'de> SeedFactory<'de, String> for StorageConfigVisitor {
    type Value = Box<dyn StorageConfig>;
    type Seed = &'static StorageKind;

    fn seed<E: de::Error>(self, tag: String) -> Result<Self::Seed, E> {
        let mut matches = inventory::iter::<StorageKind>
            .into_iter()
            .filter(|entry| entry.kind() == tag);
        let entry = matches.next().ok_or_else(|| {
            E::custom(format_args!("unknown storage type {tag}"))
        })?;
        if matches.next().is_some() {
            return Err(E::custom(format_args!(
                "duplicate storage registration {tag}"
            )));
        }
        Ok(entry)
    }
}

impl<'de> Visitor<'de> for StorageConfigVisitor {
    type Value = Box<dyn StorageConfig>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a tagged storage configuration")
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        let first = map
            .next_key::<String>()?
            .ok_or_else(|| <A::Error as de::Error>::missing_field("type"))?;
        let buffered =
            internal::Visitor::new("type", Self, PhantomData::<String>);
        if first != "type" {
            return buffered.visit_map(StorageConfigEntries {
                map,
                first_key: Some(first),
                tag_already_read: false,
            });
        }

        let tag = map.next_value::<String>()?;
        let Some(first_setting) = map.next_key::<String>()? else {
            return buffered.visit_map(MapDeserializer::new(std::iter::once(
                ("type", tag),
            )));
        };
        // Keep typed reads intact when the tag comes first.
        self.seed::<A::Error>(tag)?
            .deserialize(MapAccessDeserializer::new(StorageConfigEntries {
                map,
                first_key: Some(first_setting),
                tag_already_read: true,
            }))
    }
}

struct StorageConfigEntries<A> {
    map: A,
    first_key: Option<String>,
    tag_already_read: bool,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for StorageConfigEntries<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let key = match self.first_key.take() {
            Some(key) => Some(key),
            None => self.map.next_key::<String>()?,
        };
        if self.tag_already_read && key.as_deref() == Some("type") {
            return Err(de::Error::duplicate_field("type"));
        }
        key.map(|key| seed.deserialize(key.into_deserializer()))
            .transpose()
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.map.next_value_seed(seed)
    }
}

impl<'de> Deserialize<'de> for Box<dyn StorageConfig> {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        deserializer.deserialize_map(StorageConfigVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::{StorageConfig, StorageKind};
    use crate::domain::ConnectStorageError;

    #[test]
    fn discovery_uses_the_registered_config() {
        let registration = StorageKind::list()
            .into_iter()
            .find(|entry| entry.kind() == "test-memory")
            .expect("test provider registered");
        assert_eq!(
            serde_json::to_value(registration).expect("serialize provider"),
            serde_json::json!({
                "kind": "test-memory",
                "fields": [{"type": "text", "key": "note", "label": "Initial note"}],
            }),
        );
        let input =
            format!(r#"{{"note":"hello","type":"{}"}}"#, registration.kind());
        let config: Box<dyn StorageConfig> = serde_json::from_str(&input)
            .expect("deserialize discovered provider");
        assert_eq!(config.kind(), "test-memory");
        assert_eq!(
            serde_json::to_value(config).expect("serialize config"),
            serde_json::json!({"note": "hello", "type": "test-memory"}),
        );
    }

    #[test]
    fn tagged_input_rejects_duplicate_and_invalid_fields() {
        for input in [
            r#"["empty"]"#,
            r#"{"client_id":"test"}"#,
            r#"{"type":"onedrive","type":"onedrive","client_id":"test"}"#,
            r#"{"type":"onedrive","client_id":"a","client_id":"b"}"#,
            r#"{"client_id":"a","client_id":"b","type":"onedrive"}"#,
            r#"{"client_id":"app","binding":{"provider":"onedrive","authority":"authority","resource":"resource","client_id":"a","client_id":"b"},"type":"onedrive"}"#,
            r#"{"type":"onedrive"}"#,
            r#"{"type":"onedrive","client_id":42}"#,
            r#"{"type":"unknown"}"#,
        ] {
            assert!(
                serde_json::from_str::<Box<dyn StorageConfig>>(input).is_err(),
                "{input}"
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn storage_config_round_trip_preserves_connector_settings() {
        let config: Box<dyn StorageConfig> = toml::from_str(
            "type = \"cannot-connect\"\nerror_message = \"configured failure\"",
        )
        .expect("deserialize storage config");

        let serialized =
            toml::to_string(&config).expect("serialize storage config");
        let restored: Box<dyn StorageConfig> = toml::from_str(&serialized)
            .expect("deserialize serialized storage config");
        let cloned = restored.clone();
        drop(restored);
        assert_eq!(
            toml::to_string(&cloned).expect("serialize cloned storage config"),
            serialized
        );
        let connector = cloned.create_connector("fixture".to_owned());
        assert!(matches!(
            connector.connect().await,
            Err(ConnectStorageError::Failed { kind: "cannot-connect", message })
                if message == "configured failure"
        ));
    }
}
