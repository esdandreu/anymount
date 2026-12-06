use std::sync::Arc;

use super::{AuthStorageError, StartedAuthorization, StorageConnector};

#[typetag::serde(tag = "type")]
pub trait StorageConfig: dyn_clone::DynClone + Send + Sync {
    /// Creates a connector for this saved configuration.
    ///
    /// The caller supplies the record's stable `identity`. Clone the returned
    /// handle rather than creating another connector to share live state.
    fn create_connector(&self, identity: String) -> Arc<dyn StorageConnector>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }

    /// Starts authorization for this storage configuration.
    ///
    /// # Errors
    ///
    /// Returns an error when authorization cannot be started.
    fn start_authorization(
        self: Box<Self>,
    ) -> Result<Box<dyn StartedAuthorization>, AuthStorageError> {
        Err(AuthStorageError::NotImplemented { kind: self.kind() })
    }
}

dyn_clone::clone_trait_object!(StorageConfig);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::{ReadDirError, StoragePath},
        test_utils::test_storage_config::TestStorageConfig,
    };

    #[test]
    fn authorization_is_not_implemented_by_default() {
        let config = Box::new(TestStorageConfig {
            endpoint: None,
            bucket: "documents".to_owned(),
            username: "user".to_owned(),
            password: "secret".to_owned(),
        });

        assert!(matches!(
            config.start_authorization(),
            Err(AuthStorageError::NotImplemented { .. })
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn deserializes_test_storage_config_from_toml() {
        let config: Box<dyn StorageConfig> = toml::from_str(
            r#"
type = "test"
endpoint = "https://storage.example.test"
bucket = "documents"
username = "user"
password = "secret"
"#,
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
        let connection =
            connector.connect().await.expect("connect test storage");
        assert!(matches!(
            connection.read_dir(StoragePath::root()).await,
            Err(ReadDirError::NotSupported)
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn deserializes_test_storage_config_without_endpoint() {
        let config: Box<dyn StorageConfig> = toml::from_str(
            r#"
type = "test"
bucket = "documents"
username = "user"
password = "secret"
"#,
        )
        .expect("deserialize storage config");

        let connector = config.create_connector("fixture".to_owned());
        let connection =
            connector.connect().await.expect("connect test storage");
        assert!(matches!(
            connection.read_dir(StoragePath::root()).await,
            Err(ReadDirError::NotSupported)
        ));
    }
}
