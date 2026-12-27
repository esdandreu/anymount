use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{
        self, DeserializeOwned, DeserializeSeed, IntoDeserializer, MapAccess,
        Visitor,
        value::{MapAccessDeserializer, MapDeserializer},
    },
    ser::SerializeStruct,
};
use serde_tagged::de::{SeedFactory, internal};
use std::{fmt, marker::PhantomData, path::PathBuf};

use super::{
    AuthStorageError, DriverConfig, StartedAuthorization, StorageConnector,
};

pub struct Config {
    pub mount: MountConfig,
    pub driver: Option<Box<dyn DriverConfig>>,
}

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    pub storage: Box<dyn StorageConfig>,
}

/// Names a required, non-secret text field in a storage configuration.
#[derive(Debug, serde::Serialize)]
pub struct StorageField {
    pub key: &'static str,
    pub label: &'static str,
}

/// Configures a storage provider.
///
/// Serialize settings as a map, or use a unit struct for providers with no
/// settings. The registry adds the reserved `type` field.
pub trait StorageConfig:
    StorageConfigTag + erased_serde::Serialize + dyn_clone::DynClone + Send + Sync
{
    /// Returns the tag used by saved configurations and discovery.
    fn tag() -> &'static str
    where
        Self: Sized;

    /// Returns the public setup label, or `None` to omit the provider.
    fn label() -> Option<&'static str>
    where
        Self: Sized,
    {
        None
    }

    /// Reports whether browser setup requires a directory handle.
    fn needs_directory() -> bool
    where
        Self: Sized,
    {
        false
    }

    /// Lists the public text fields needed for setup.
    fn fields() -> &'static [StorageField]
    where
        Self: Sized,
    {
        &[]
    }

    /// Creates a local connector for the host's stable record identity.
    ///
    /// Drivers may clone these settings first. Keep live state in the connector.
    fn create_connector(&self, identity: String) -> Box<dyn StorageConnector>;

    /// Starts authorization for this storage configuration.
    ///
    /// # Errors
    ///
    /// Returns an error when authorization is unsupported or cannot start.
    fn start_authorization(
        self: Box<Self>,
    ) -> Result<Box<dyn StartedAuthorization>, AuthStorageError> {
        Err(AuthStorageError::NotImplemented { kind: self.kind() })
    }

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

#[doc(hidden)]
pub trait StorageConfigTag {
    fn storage_tag(&self) -> &'static str;
}

impl<T: StorageConfig> StorageConfigTag for T {
    fn storage_tag(&self) -> &'static str {
        T::tag()
    }
}

/// Links a concrete config to discovery and tagged deserialization.
#[derive(Debug)]
pub struct StorageRegistration {
    tag: fn() -> &'static str,
    label: fn() -> Option<&'static str>,
    needs_directory: fn() -> bool,
    fields: fn() -> &'static [StorageField],
    deserialize:
        for<'de> fn(
            &mut dyn erased_serde::Deserializer<'de>,
        )
            -> Result<Box<dyn StorageConfig>, erased_serde::Error>,
}

impl StorageRegistration {
    /// Creates a registration to submit through `inventory`.
    pub const fn new<T: StorageConfig + DeserializeOwned + 'static>() -> Self {
        Self {
            tag: T::tag,
            label: T::label,
            needs_directory: T::needs_directory,
            fields: T::fields,
            deserialize: |deserializer| {
                erased_serde::deserialize::<T>(deserializer)
                    .map(|config| Box::new(config) as Box<dyn StorageConfig>)
            },
        }
    }

    /// Returns the tag used to decode this config.
    pub fn tag(&self) -> &'static str {
        (self.tag)()
    }

    /// Reports whether the provider supplies public setup metadata.
    pub fn discoverable(&self) -> bool {
        (self.label)().is_some()
    }
}

impl Serialize for StorageRegistration {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut state =
            serializer.serialize_struct("StorageRegistration", 4)?;
        state.serialize_field("kind", &(self.tag)())?;
        state.serialize_field("label", &(self.label)())?;
        state.serialize_field("needs_directory", &(self.needs_directory)())?;
        state.serialize_field("fields", &(self.fields)())?;
        state.end()
    }
}

inventory::collect!(StorageRegistration);

struct ConfigSeed(&'static StorageRegistration);

impl<'de> DeserializeSeed<'de> for ConfigSeed {
    type Value = Box<dyn StorageConfig>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        let mut erased = <dyn erased_serde::Deserializer>::erase(deserializer);
        (self.0.deserialize)(&mut erased).map_err(de::Error::custom)
    }
}

struct ConfigSeedFactory;

impl<'de> SeedFactory<'de, String> for ConfigSeedFactory {
    type Value = Box<dyn StorageConfig>;
    type Seed = ConfigSeed;

    fn seed<E: de::Error>(self, tag: String) -> Result<Self::Seed, E> {
        let mut matches = inventory::iter::<StorageRegistration>
            .into_iter()
            .filter(|entry| entry.tag() == tag);
        let entry = matches.next().ok_or_else(|| {
            E::custom(format_args!("unknown storage type {tag}"))
        })?;
        if matches.next().is_some() {
            return Err(E::custom(format_args!(
                "duplicate storage registration {tag}"
            )));
        }
        Ok(ConfigSeed(entry))
    }
}

struct ConfigVisitor;

impl<'de> Visitor<'de> for ConfigVisitor {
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
        let tagged = internal::Visitor::new(
            "type",
            ConfigSeedFactory,
            PhantomData::<String>,
        );
        if first != "type" {
            return tagged.visit_map(ConfigEntries {
                map,
                pending: Some(first),
                reject_tag: false,
            });
        }

        let tag = map.next_value::<String>()?;
        let Some(first_setting) = map.next_key::<String>()? else {
            return tagged.visit_map(MapDeserializer::new(std::iter::once((
                "type", tag,
            ))));
        };
        // Keep typed reads intact when the tag comes first.
        ConfigSeedFactory.seed::<A::Error>(tag)?.deserialize(
            MapAccessDeserializer::new(ConfigEntries {
                map,
                pending: Some(first_setting),
                reject_tag: true,
            }),
        )
    }
}

struct ConfigEntries<A> {
    map: A,
    pending: Option<String>,
    reject_tag: bool,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for ConfigEntries<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let key = match self.pending.take() {
            Some(key) => Some(key),
            None => self.map.next_key::<String>()?,
        };
        key.map(|key| {
            if self.reject_tag && key == "type" {
                return Err(de::Error::duplicate_field("type"));
            }
            seed.deserialize(key.into_deserializer())
        })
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
        deserializer.deserialize_map(ConfigVisitor)
    }
}

struct UntaggedConfig<'a>(&'a dyn StorageConfig);

impl Serialize for UntaggedConfig<'_> {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        erased_serde::serialize(self.0, serializer)
    }
}

#[derive(Serialize)]
struct TaggedConfig<'a> {
    #[serde(rename = "type")]
    tag: &'static str,
    #[serde(flatten)]
    settings: UntaggedConfig<'a>,
}

impl Serialize for dyn StorageConfig {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        TaggedConfig {
            tag: self.storage_tag(),
            settings: UntaggedConfig(self),
        }
        .serialize(serializer)
    }
}

dyn_clone::clone_trait_object!(StorageConfig);

#[cfg(test)]
mod tests {
    use super::{AuthStorageError, StorageConfig, StorageRegistration};
    use crate::{
        domain::ConnectStorageError, test_utils::mocks::EmptyStorageConfig,
    };

    #[test]
    fn discovery_uses_the_registered_config() {
        let registration = inventory::iter::<StorageRegistration>
            .into_iter()
            .find(|entry| entry.tag() == "test-memory")
            .expect("test provider registered");
        assert_eq!(
            serde_json::to_value(registration).expect("serialize provider"),
            serde_json::json!({
                "kind": "test-memory",
                "label": "Test memory",
                "needs_directory": false,
                "fields": [{"key": "note", "label": "Initial note"}],
            }),
        );
        let input =
            format!(r#"{{"note":"hello","type":"{}"}}"#, registration.tag());
        let config: Box<dyn StorageConfig> = serde_json::from_str(&input)
            .expect("deserialize discovered provider");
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

    #[test]
    fn authorization_is_not_implemented_by_default() {
        let config = Box::new(EmptyStorageConfig);

        assert!(matches!(
            config.start_authorization(),
            Err(AuthStorageError::NotImplemented { .. })
        ));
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
            Err(ConnectStorageError::Failed { message, .. }) if message == "configured failure"
        ));
    }
}
