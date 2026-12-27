use std::path::PathBuf;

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

/// Describes the public inputs a host needs to offer a storage kind.
///
/// Register it with [`register_storage_config!`](crate::register_storage_config).
#[derive(Debug, serde::Serialize)]
pub struct StorageKind {
    pub kind: &'static str,
    pub label: &'static str,
    pub needs_directory: bool,
    pub fields: &'static [StorageField],
}

inventory::collect!(StorageKind);

/// Registers a tagged storage configuration and its discovery descriptor.
///
/// Put platform conditions on the whole invocation so both registrations
/// are enabled together.
#[macro_export]
macro_rules! register_storage_config {
    (
        kind: $kind:literal,
        label: $label:literal,
        needs_directory: $needs_directory:expr,
        fields: $fields:expr,
        impl StorageConfig for $config:ty { $($body:tt)* }
    ) => {
        const _: () = {
            use $crate::__storage_config_typetag as typetag;

            #[typetag::serde(name = $kind)]
            impl $crate::domain::StorageConfig for $config {
                $($body)*
            }

            $crate::__submit_storage_kind! {
                $crate::domain::StorageKind {
                    kind: $kind,
                    label: $label,
                    needs_directory: $needs_directory,
                    fields: $fields,
                }
            }
        };
    };
}

/// Names a required, non-secret text field in a storage configuration.
#[derive(Debug, serde::Serialize)]
pub struct StorageField {
    pub key: &'static str,
    pub label: &'static str,
}

#[typetag::serde(tag = "type")]
pub trait StorageConfig: dyn_clone::DynClone + Send + Sync {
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

dyn_clone::clone_trait_object!(StorageConfig);

#[cfg(test)]
mod tests {
    use super::{AuthStorageError, StorageConfig};
    use crate::{
        domain::ConnectStorageError, test_utils::mocks::EmptyStorageConfig,
    };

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
