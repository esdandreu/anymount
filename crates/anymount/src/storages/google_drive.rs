mod google_drive_storage;

pub use google_drive_storage::GoogleDriveStorage;
use google_drive_storage::{PendingCreates, with_runtime};

use crate::domain::{
    ConnectStorageError, Storage, StorageConfig, StorageConnector, StorageKind,
};
use crate::oauth_runtime::OAuthRuntime;
use oauth2::http::HeaderValue;
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GoogleDriveConfig {
    access_token: Option<String>,
    #[serde(default = "default_root")]
    root_id: String,
}

fn default_root() -> String {
    "root".into()
}

impl GoogleDriveConfig {
    const KIND: StorageKind = StorageKind::new::<Self>("gdrive", None);
}

inventory::submit! { GoogleDriveConfig::KIND }

impl StorageConfig for GoogleDriveConfig {
    fn kind(&self) -> &'static str {
        Self::KIND.kind()
    }

    fn create_connector(&self, _identity: String) -> Box<dyn StorageConnector> {
        Box::new(GoogleDriveConnector {
            config: self.clone(),
            pending_creates: PendingCreates::default(),
        })
    }
}

struct GoogleDriveConnector {
    config: GoogleDriveConfig,
    pending_creates: PendingCreates,
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for GoogleDriveConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        let kind = GoogleDriveConfig::KIND.kind();
        let token = self
            .config
            .access_token
            .as_deref()
            .filter(|token| !token.is_empty())
            .ok_or(ConnectStorageError::NotAuthenticated { kind })?;
        if !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(ConnectStorageError::Failed {
                kind,
                message: "invalid Google Drive access token".into(),
            });
        }
        if self.config.root_id.trim().is_empty() {
            return Err(ConnectStorageError::Failed {
                kind,
                message: "root_id must not be empty".into(),
            });
        }
        let mut authorization =
            HeaderValue::try_from(format!("Bearer {token}")).map_err(|_| {
                ConnectStorageError::Failed {
                    kind,
                    message: "invalid Google Drive access token".into(),
                }
            })?;
        authorization.set_sensitive(true);
        let http = OAuthRuntime::new().map_err(|error| {
            ConnectStorageError::Failed {
                kind,
                message: error.to_string(),
            }
        })?;
        Ok(Box::new(with_runtime(
            self.config.root_id.clone(),
            authorization,
            http,
            self.pending_creates.clone(),
        )))
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::{ConnectStorageError, StorageConfig};

    #[tokio::test(flavor = "current_thread")]
    async fn missing_credentials_require_authentication() {
        let config: Box<dyn StorageConfig> =
            serde_json::from_str(r#"{"type":"gdrive"}"#)
                .expect("registered provider");
        assert!(matches!(
            config.create_connector("drive".into()).connect().await,
            Err(ConnectStorageError::NotAuthenticated { kind: "gdrive" })
        ));
    }
}
