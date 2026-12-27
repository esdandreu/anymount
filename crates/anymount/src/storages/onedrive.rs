//! Implements OneDrive storage and authorization.

mod oauth_runtime;
mod one_drive_connector;
mod one_drive_storage;
mod one_drive_write_session;

pub use one_drive_storage::OneDriveStorage;

use crate::domain::{
    AuthorizationError, ConnectStorageError, Storage, StorageConfig,
    StorageConnector, StorageField, StorageRegistration,
};
use oauth_runtime::OAuthRuntime;
use one_drive_connector::{OneDriveConnector, RequestCredential};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf};

const DEFAULT_TOKEN_EXPIRY_BUFFER_SECS: u64 = 60;

/// Records the registration and resource to which the provider grant belongs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct GrantBinding {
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
struct OneDriveConfig {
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
    fn into_connector(
        self,
        identity: String,
    ) -> Result<OneDriveConnector, AuthorizationError> {
        one_drive_connector::with_runtime(self, identity, OAuthRuntime::new()?)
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
inventory::submit! { StorageRegistration::new::<OneDriveConfig>() }

impl StorageConfig for OneDriveConfig {
    fn tag() -> &'static str {
        "onedrive"
    }

    fn label() -> Option<&'static str> {
        Some("OneDrive")
    }

    fn fields() -> &'static [StorageField] {
        &[StorageField::Text {
            key: "client_id",
            label: "Microsoft application (client) ID",
        }]
    }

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
mod test_utils;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{
        OneDriveConfig,
        one_drive_connector::with_runtime,
        test_utils::{FakeOAuthRuntime, config, connector},
    };
    use crate::domain::{
        AuthorizationError, StorageConfig, StorageRegistration,
    };
    use serde_json::json;

    #[test]
    fn discovered_configuration_round_trips_native_formats() {
        let kind = inventory::iter::<StorageRegistration>
            .into_iter()
            .find(|kind| kind.tag() == "onedrive")
            .expect("discover OneDrive");
        let config: Box<dyn StorageConfig> = serde_json::from_value(json!({
            "type": kind.tag(),
            "client_id": "test-client",
        }))
        .expect("deserialize discovered type");
        let toml = toml::to_string(&config).expect("serialize TOML");
        let restored: Box<dyn StorageConfig> =
            toml::from_str(&toml).expect("deserialize TOML");
        let yaml = serde_yaml::to_string(&restored).expect("serialize YAML");
        let restored: Box<dyn StorageConfig> =
            serde_yaml::from_str(&yaml).expect("deserialize YAML");
        assert_eq!(
            serde_json::to_value(restored).expect("serialize restored config"),
            serde_json::to_value(config).expect("serialize original config"),
        );
    }

    #[test]
    fn tagged_yaml_preserves_typed_string_reads_and_rejects_duplicates() {
        let config: Box<dyn StorageConfig> =
            serde_yaml::from_str("type: onedrive\nclient_id: 123\n")
                .expect("read YAML client ID as text");
        assert_eq!(
            serde_json::to_value(config).expect("encode config")["client_id"],
            "123"
        );

        for input in [
            "type: onedrive\ntype: onedrive\nclient_id: test",
            "type: onedrive\nclient_id: a\nclient_id: b",
            "type: onedrive\n",
        ] {
            assert!(
                serde_yaml::from_str::<Box<dyn StorageConfig>>(input).is_err(),
                "{input}"
            );
        }
        for input in [
            "type = 'onedrive'\ntype = 'onedrive'\nclient_id = 'test'",
            "type = 'onedrive'\nclient_id = 'a'\nclient_id = 'b'",
            "type = 'onedrive'",
        ] {
            assert!(
                toml::from_str::<Box<dyn StorageConfig>>(input).is_err(),
                "{input}"
            );
        }
    }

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
