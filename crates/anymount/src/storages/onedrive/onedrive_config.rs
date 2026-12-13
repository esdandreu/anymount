use crate::drivers::OwnershipGuard;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime};
use std::{path::PathBuf, sync::Arc};
use thiserror::Error;

use super::authorization::OneDriveAuthorization;
use super::token_source::{self, OneDriveTokenSource, jwt_expires_at};
use super::{DEFAULT_TOKEN_EXPIRY_BUFFER_SECS, OneDriveStorage, UreqHttpGet};
use crate::{
    domain::{
        AuthorizationError, ConnectStorageError, Storage, StorageConfig,
        StorageConnector,
    },
    storages::{AuthStorageError, StartedAuthorization, StorageProvider},
};

#[derive(Debug, Error)]
enum ConnectError {
    #[error("{message}")]
    InvalidConfig { message: &'static str },

    #[error("token access failed")]
    Token {
        #[source]
        source: token_source::Error,
    },
}

impl From<ConnectError> for ConnectStorageError {
    fn from(error: ConnectError) -> Self {
        Self::Failed {
            kind: "onedrive",
            message: error.to_string(),
        }
    }
}

/// OneDrive storage configuration.
///
/// At least one of `access_token` or `refresh_token` must be set. If only
/// `access_token` is set it must not be expired. Optional `client_id` defaults
/// to the built-in Azure app when refreshing. Optional
/// `token_expiry_buffer_secs` defaults to 60.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OneDriveConfig {
    pub root: PathBuf,
    pub endpoint: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub client_id: Option<String>,
    pub token_expiry_buffer_secs: Option<u64>,
}

impl OneDriveConfig {
    /// Validates the config and creates the storage.
    ///
    /// # Errors
    ///
    /// Returns `NotAuthenticated` when credentials are absent. Returns a
    /// connection failure when the configured credentials are unusable.
    pub fn connect(
        mut self,
    ) -> std::result::Result<OneDriveStorage, ConnectStorageError> {
        self.validate_credentials()?;
        let endpoint_len = self.endpoint.trim_end_matches('/').len();
        self.endpoint.truncate(endpoint_len);
        let token_source = OneDriveTokenSource::new(
            self.refresh_token,
            self.access_token,
            self.client_id,
            self.token_expiry_buffer_secs,
        )
        .map_err(|source| -> ConnectStorageError {
            ConnectError::Token { source }.into()
        })?;
        Ok(OneDriveStorage {
            root: self.root,
            endpoint: self.endpoint,
            token: Arc::new(token_source),
            fetch: Arc::new(UreqHttpGet::new()),
        })
    }

    fn validate_credentials(
        &self,
    ) -> std::result::Result<(), ConnectStorageError> {
        let has_access = self.access_token.is_some();
        let has_refresh = self.refresh_token.is_some();
        if !has_access && !has_refresh {
            return Err(ConnectStorageError::NotAuthenticated {
                kind: "onedrive",
            });
        }
        let buffer_secs = self
            .token_expiry_buffer_secs
            .unwrap_or(DEFAULT_TOKEN_EXPIRY_BUFFER_SECS);
        if has_access && !has_refresh {
            let token = self.access_token.as_deref().ok_or_else(
                || -> ConnectStorageError {
                    ConnectError::InvalidConfig {
                        message: "access_token required",
                    }
                    .into()
                },
            )?;
            if let Some(exp) = jwt_expires_at(token) {
                let now = SystemTime::now();
                let buffer = Duration::from_secs(buffer_secs);
                if exp <= now + buffer {
                    return Err(ConnectError::InvalidConfig {
                        message: "access_token is expired and no refresh_token provided",
                    }
                    .into());
                }
            }
        }
        Ok(())
    }
}

#[typetag::serde(name = "onedrive")]
impl StorageConfig for OneDriveConfig {}

inventory::submit! {
    crate::storages::StorageAdapter::new::<OneDriveConfig>()
}

impl StorageProvider for OneDriveConfig {
    fn create_connector(
        &self,
        _identity: String,
        _ownership: Option<OwnershipGuard>,
    ) -> std::result::Result<
        std::rc::Rc<dyn StorageConnector>,
        AuthorizationError,
    > {
        Ok(std::rc::Rc::new(OneDriveConnector::new(self.clone())))
    }
    fn start_authorization(
        self: Box<Self>,
    ) -> std::result::Result<Box<dyn StartedAuthorization>, AuthStorageError>
    {
        OneDriveAuthorization::start(*self).map(|authorization| {
            Box::new(authorization) as Box<dyn StartedAuthorization>
        })
    }
}

struct OneDriveConnector {
    config: OneDriveConfig,
    storage: Mutex<Option<OneDriveStorage>>,
}

impl OneDriveConnector {
    fn new(config: OneDriveConfig) -> Self {
        Self {
            config,
            storage: Mutex::new(None),
        }
    }

    fn open(
        &self,
    ) -> std::result::Result<OneDriveStorage, ConnectStorageError> {
        let mut storage = self.storage.lock();
        if let Some(storage) = storage.as_ref() {
            self.config.validate_credentials()?;
            return Ok(storage.clone());
        }
        Ok(storage.insert(self.config.clone().connect()?).clone())
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for OneDriveConnector {
    async fn connect(
        &self,
    ) -> std::result::Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(self.open()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storages::create_connector;

    #[test]
    fn config_without_token_is_not_authenticated() {
        let config = OneDriveConfig {
            root: PathBuf::from("/"),
            endpoint: "https://graph.microsoft.com/v1.0".into(),
            access_token: None,
            refresh_token: None,
            client_id: None,
            token_expiry_buffer_secs: None,
        };
        let Err(error) = config.connect() else {
            panic!("config should fail")
        };
        assert!(matches!(
            error,
            ConnectStorageError::NotAuthenticated { kind: "onedrive" }
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn storage_config_deserializes_and_reports_missing_authorization() {
        let config: Box<dyn StorageConfig> = toml::from_str(
            r#"
type = "onedrive"
root = "/"
endpoint = "https://graph.microsoft.com/v1.0"
"#,
        )
        .expect("deserialize OneDrive config");

        let connector =
            create_connector(config.as_ref(), "workspace".to_owned(), None)
                .expect("create OneDrive connector");
        assert!(matches!(
            connector.connect().await,
            Err(ConnectStorageError::NotAuthenticated { kind: "onedrive" })
        ));
    }

    #[test]
    fn config_ok_with_refresh_token_without_client_id() {
        let config = OneDriveConfig {
            root: PathBuf::from("/"),
            endpoint: "https://graph.microsoft.com/v1.0".into(),
            access_token: None,
            refresh_token: Some("rt".into()),
            client_id: None,
            token_expiry_buffer_secs: None,
        };
        let r = config.connect();
        assert!(r.is_ok());
    }

    #[test]
    fn config_ok_with_refresh_token_and_client_id() {
        let config = OneDriveConfig {
            root: PathBuf::from("/"),
            endpoint: "https://graph.microsoft.com/v1.0".into(),
            access_token: None,
            refresh_token: Some("rt".into()),
            client_id: Some("cid".into()),
            token_expiry_buffer_secs: None,
        };
        let r = config.connect();
        assert!(r.is_ok());
    }

    #[test]
    fn config_ok_with_valid_access_token() {
        let payload_b64 = "eyJleHAiOjI1MDAwMDAwMDB9"; // exp far in future
        let token = format!("h.{}.sig", payload_b64);
        let config = OneDriveConfig {
            root: PathBuf::from("/"),
            endpoint: "https://graph.microsoft.com/v1.0".into(),
            access_token: Some(token),
            refresh_token: None,
            client_id: None,
            token_expiry_buffer_secs: None,
        };
        let r = config.connect();
        assert!(r.is_ok());
    }

    #[test]
    fn config_fails_expired_access_token_without_refresh() {
        // Valid JWT with exp in the past so jwt_expires_at returns Some(past time).
        let token = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjEwMDAwMDAwMDB9.c2ln";
        let config = OneDriveConfig {
            root: PathBuf::from("/"),
            endpoint: "https://graph.microsoft.com/v1.0".into(),
            access_token: Some(token.to_string()),
            refresh_token: None,
            client_id: None,
            token_expiry_buffer_secs: None,
        };
        let r = config.connect();
        let Err(e) = r else {
            panic!("expected config to fail")
        };
        assert!(e.to_string().contains("expired"));
    }

    #[test]
    fn connector_lazily_shares_token_source_only_with_its_own_handles() {
        let config = OneDriveConfig {
            root: PathBuf::from("/"),
            endpoint: "https://graph.microsoft.com/v1.0".into(),
            access_token: None,
            refresh_token: Some("rt".into()),
            client_id: None,
            token_expiry_buffer_secs: None,
        };
        let connector = OneDriveConnector::new(config.clone());
        let other_connector = OneDriveConnector::new(config);
        assert!(connector.storage.lock().is_none());

        let first = connector.open().expect("open first storage handle");
        let second = connector.open().expect("open second storage handle");
        let other = other_connector.open().expect("open independent handle");

        assert!(Arc::ptr_eq(&first.token, &second.token));
        assert!(!Arc::ptr_eq(&first.token, &other.token));
    }
}
