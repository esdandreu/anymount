//! Implements OneDrive storage and authorization.

mod one_drive_connector;
mod one_drive_storage;
mod one_drive_write_session;

pub use one_drive_connector::{
    OneDriveConnector, OneDriveStatus, RequestCredential,
};
pub use one_drive_storage::{OneDriveDirEntry, OneDriveStorage};

use crate::{
    domain::{
        AuthorizationError, ConnectStorageError, Storage, StorageConfig,
        StorageConnector,
    },
    drivers::oauth_runtime as runtime,
};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf};

const DEFAULT_TOKEN_EXPIRY_BUFFER_SECS: u64 = 60;

/// Records the registration and resource to which the provider grant belongs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBinding {
    pub provider: String,
    pub client_id: String,
    pub authority: String,
    pub resource: String,
}

/// Encodes OneDrive credentials directly in the host's local configuration.
///
/// Set `client_id` to the public app registration used for sign-in.
/// Access tokens are opaque. Unknown expiry and absent refresh tokens are valid.
#[derive(Clone, Deserialize, Serialize)]
pub struct OneDriveConfig {
    #[serde(default)]
    pub root: PathBuf,
    #[serde(default = "default_endpoint")]
    pub endpoint: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub client_id: String,
    pub token_expiry_buffer_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding: Option<GrantBinding>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub credential_generation: u64,
}
fn default_endpoint() -> String {
    "https://graph.microsoft.com/v1.0".into()
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}
impl fmt::Debug for OneDriveConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OneDriveConfig")
            .field("credential_generation", &self.credential_generation)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}
impl OneDriveConfig {
    /// Creates an independent connector from the saved credentials.
    ///
    /// # Errors
    ///
    /// Rejects unsupported resource endpoints and mismatched grant bindings,
    /// or returns a setup error if the HTTP runtime cannot initialize.
    pub fn into_connector(
        self,
        identity: String,
    ) -> Result<OneDriveConnector, AuthorizationError> {
        one_drive_connector::with_runtime(
            self,
            identity,
            runtime::OAuthRuntime::new()?,
        )
    }
    fn expected_binding(&self) -> GrantBinding {
        GrantBinding {
            provider: "onedrive".into(),
            client_id: self.client_id.clone(),
            authority: "https://login.microsoftonline.com/common/oauth2/v2.0"
                .into(),
            resource: self.endpoint.trim_end_matches('/').into(),
        }
    }
    fn validate(&self) -> Result<(), AuthorizationError> {
        let endpoint = self.endpoint.trim_end_matches('/');
        if !matches!(
            endpoint,
            "https://graph.microsoft.com/v1.0"
                | "https://graph.microsoft.com/beta"
        ) {
            return Err(AuthorizationError::Setup);
        }
        if self.client_id.trim().is_empty() {
            return Err(AuthorizationError::Setup);
        }
        if self
            .binding
            .as_ref()
            .is_some_and(|binding| binding != &self.expected_binding())
        {
            return Err(AuthorizationError::Setup);
        }
        Ok(())
    }
}
fn connect_error(error: AuthorizationError) -> ConnectStorageError {
    if error == AuthorizationError::SignInRequired {
        ConnectStorageError::NotAuthenticated { kind: "onedrive" }
    } else {
        ConnectStorageError::Failed {
            kind: "onedrive",
            message: error.to_string(),
        }
    }
}
#[typetag::serde(name = "onedrive")]
impl StorageConfig for OneDriveConfig {
    fn create_connector(&self, identity: String) -> Box<dyn StorageConnector> {
        match self.clone().into_connector(identity) {
            Ok(connector) => Box::new(connector),
            Err(error) => Box::new(FailedOneDriveConnector(error)),
        }
    }
}

struct FailedOneDriveConnector(AuthorizationError);

#[async_trait::async_trait(?Send)]
impl StorageConnector for FailedOneDriveConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Err(connect_error(self.0))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod test_utils {
    use super::{
        OneDriveConfig, OneDriveConnector, one_drive_connector::with_runtime,
    };
    use crate::domain::CredentialUpdate;
    use crate::test_utils::mocks::FakeOAuthRuntime;
    use serde_json::json;

    pub fn config() -> OneDriveConfig {
        serde_json::from_value(json!({
            "root":"", "endpoint":"https://graph.microsoft.com/v1.0",
            "client_id":"test-public-client", "access_token":"opaque-old-access",
            "refresh_token":"old-refresh", "token_expiry_buffer_secs":0
        }))
        .expect("OneDrive configuration")
    }

    pub fn connector(fake: &FakeOAuthRuntime) -> OneDriveConnector {
        with_runtime(config(), "record-one".into(), fake.runtime())
            .expect("session")
    }

    pub fn token(access: &str, refresh: Option<&str>) -> serde_json::Value {
        let mut value = json!({"access_token":access,"token_type":"Bearer","expires_in":3600,"scope":"Files.ReadWrite"});
        if let Some(refresh) = refresh {
            value["refresh_token"] = json!(refresh);
        }
        value
    }

    pub fn snapshot(connector: &OneDriveConnector) -> serde_json::Value {
        let update =
            connector.credential_snapshot(0).expect("credential update");
        let mut snapshot = json!({});
        for field in update.fields {
            if let Some(value) = field.value {
                let target = field
                    .path
                    .iter()
                    .fold(&mut snapshot, |current, key| &mut current[*key]);
                *target = value;
            }
        }
        snapshot
    }

    pub fn credential_field<'a>(
        update: &'a CredentialUpdate,
        path: &[&str],
    ) -> Option<&'a serde_json::Value> {
        update
            .fields
            .iter()
            .find(|field| field.path == path)
            .expect("credential field")
            .value
            .as_ref()
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{
        OneDriveConfig,
        one_drive_connector::with_runtime,
        test_utils::{config, connector},
    };
    use crate::domain::AuthorizationError;
    use crate::test_utils::mocks::FakeOAuthRuntime;
    use serde_json::json;

    #[test]
    fn configuration_requires_an_explicit_client_id() {
        assert!(
            serde_json::from_value::<OneDriveConfig>(json!({
                "refresh_token": "test-token"
            }))
            .is_err()
        );
        let mut config = config();
        config.client_id = " ".into();
        assert!(matches!(
            config.into_connector("drive".into()),
            Err(AuthorizationError::Setup)
        ));
    }

    #[test]
    fn configuration_binding_and_debug_are_safe() {
        let fake = FakeOAuthRuntime::new(1000);
        let connector = connector(&fake);
        let rendered = format!("{:?} {:?}", config(), connector);
        assert!(!rendered.contains("opaque-old-access"));
        assert!(!rendered.contains("old-refresh"));
        let mut malicious = config();
        malicious.endpoint = "https://evil.example/v1.0".into();
        assert!(matches!(
            with_runtime(malicious, "copy".into(), fake.runtime()),
            Err(AuthorizationError::Setup)
        ));
    }
}
