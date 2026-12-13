use std::{any::Any, path::PathBuf};

pub struct Config {
    pub mount: MountConfig,
    pub driver: Option<Box<dyn DriverConfig>>,
}

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    pub storage: Box<dyn StorageConfig>,
}

#[typetag::serde(tag = "type")]
pub trait StorageConfig: dyn_clone::DynClone + Send + Sync + Any {
    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

dyn_clone::clone_trait_object!(StorageConfig);

#[typetag::serde(tag = "type")]
pub trait DriverConfig: Send + Sync + Any {
    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

#[cfg(test)]
mod tests {
    use super::StorageConfig;
    use crate::storages::{
        AuthStorageError, create_connector, start_authorization,
    };
    use crate::{
        domain::ConnectStorageError, test_utils::mocks::EmptyStorageConfig,
    };

    #[test]
    fn authorization_is_not_implemented_by_default() {
        let config = Box::new(EmptyStorageConfig);

        assert!(matches!(
            start_authorization(config),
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
        let connector = create_connector(cloned.as_ref(), "fixture".to_owned())
            .expect("create connector");
        assert!(matches!(
            connector.connect().await,
            Err(ConnectStorageError::Failed { message, .. }) if message == "configured failure"
        ));
    }
}
