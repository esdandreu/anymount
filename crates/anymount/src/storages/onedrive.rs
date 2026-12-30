//! Implements OneDrive storage and authorization.

mod grant_binding;
mod oauth_runtime;
mod one_drive_connector;
mod one_drive_storage;
mod one_drive_write_session;

pub use one_drive_storage::OneDriveStorage;

use crate::domain::{
    AuthorizationError, ConnectStorageError, ConnectorContext, StorageConfig,
    StorageConnector, StorageField, StorageKind,
};
use grant_binding::GrantBinding;
use oauth_runtime::OAuthRuntime;
use one_drive_connector::{OneDriveConnector, RequestCredential};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf};

const DEFAULT_TOKEN_EXPIRY_BUFFER_SECS: u64 = 60;

/// Encodes OneDrive credentials directly in the host's local configuration.
///
/// An explicit `client_id` overrides the application's public registration.
/// Access tokens are opaque. Unknown expiry and absent refresh tokens are valid.
#[derive(Clone, Deserialize, Serialize)]
struct OneDriveConfig {
    #[serde(default)]
    pub root: PathBuf,
    #[serde(default = "default_endpoint")]
    pub endpoint: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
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
    const KIND: StorageKind = StorageKind::new::<Self>(
        "onedrive",
        Some(&[StorageField::Text {
            key: "client_id",
            label: "Microsoft application (client) ID",
            required: false,
        }]),
    );

    fn resolve_binding(
        &self,
        context: &ConnectorContext,
    ) -> Result<GrantBinding, ConnectStorageError> {
        let endpoint = self.endpoint.trim_end_matches('/');
        if !matches!(
            endpoint,
            "https://graph.microsoft.com/v1.0"
                | "https://graph.microsoft.com/beta"
        ) {
            return Err(connect_error(AuthorizationError::Setup));
        }
        let setup_error = |message: &str| ConnectStorageError::Failed {
            kind: Self::KIND.kind(),
            message: message.into(),
        };
        let client_id = match self.client_id.as_deref() {
            Some(client_id) if client_id.trim().is_empty() => {
                return Err(setup_error("storage.client_id must not be blank"));
            }
            Some(client_id) => client_id,
            None => context.onedrive_client_id().ok_or_else(|| {
                setup_error(
                    "set storage.client_id or provide an application OneDrive client ID",
                )
            })?,
        };
        Ok(GrantBinding {
            provider: Self::KIND.kind().into(),
            client_id: client_id.into(),
            authority: "https://login.microsoftonline.com/common/oauth2/v2.0"
                .into(),
            resource: endpoint.into(),
        })
    }
}
fn connect_error(error: AuthorizationError) -> ConnectStorageError {
    let kind = OneDriveConfig::KIND.kind();
    if error == AuthorizationError::SignInRequired {
        ConnectStorageError::NotAuthenticated { kind }
    } else {
        ConnectStorageError::Failed {
            kind,
            message: error.to_string(),
        }
    }
}
inventory::submit! { OneDriveConfig::KIND }

impl StorageConfig for OneDriveConfig {
    fn kind(&self) -> &'static str {
        Self::KIND.kind()
    }

    fn create_connector(
        &self,
        identity: String,
        context: &ConnectorContext,
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError> {
        let binding = self.resolve_binding(context)?;
        let runtime = OAuthRuntime::new().map_err(connect_error)?;
        Ok(Box::new(OneDriveConnector::new(
            self.clone(),
            identity,
            binding,
            runtime,
        )))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod test_utils;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{
        OneDriveConfig,
        test_utils::{FakeOAuthRuntime, config, connector, with_runtime},
    };
    use crate::domain::{
        ConnectStorageError, ConnectorContext, StorageConfig, StorageField,
        StorageKind,
    };
    use serde_json::{Value, json};

    #[test]
    fn discovered_configuration_round_trips_native_formats() {
        let kind = StorageKind::list()
            .into_iter()
            .find(|entry| entry.kind() == "onedrive")
            .expect("discover OneDrive");
        assert!(matches!(
            kind.fields(),
            Some([StorageField::Text {
                key: "client_id",
                required: false,
                ..
            }])
        ));
        for settings in [
            json!({"type": kind.kind(), "client_id": "test-client"}),
            json!({"type": kind.kind()}),
        ] {
            let config: Box<dyn StorageConfig> =
                serde_json::from_value(settings)
                    .expect("deserialize discovered type");
            let toml = toml::to_string(&config).expect("serialize TOML");
            let restored: Box<dyn StorageConfig> =
                toml::from_str(&toml).expect("deserialize TOML");
            let yaml =
                serde_yaml::to_string(&restored).expect("serialize YAML");
            let restored: Box<dyn StorageConfig> =
                serde_yaml::from_str(&yaml).expect("deserialize YAML");
            assert_eq!(
                serde_json::to_value(restored)
                    .expect("serialize restored config"),
                serde_json::to_value(config)
                    .expect("serialize original config"),
            );
        }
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
        ] {
            assert!(
                serde_yaml::from_str::<Box<dyn StorageConfig>>(input).is_err(),
                "{input}"
            );
        }
        for input in [
            "type = 'onedrive'\ntype = 'onedrive'\nclient_id = 'test'",
            "type = 'onedrive'\nclient_id = 'a'\nclient_id = 'b'",
        ] {
            assert!(
                toml::from_str::<Box<dyn StorageConfig>>(input).is_err(),
                "{input}"
            );
        }
    }

    #[tokio::test]
    async fn onedrive_client_id_uses_explicit_override_or_application_default()
    {
        let default =
            ConnectorContext::new(Some("app-id".into())).expect("app default");
        for (settings, context, expected) in [
            (json!({}), &default, "app-id"),
            (json!({"client_id": null}), &default, "app-id"),
            (json!({"client_id": "mount-id"}), &default, "mount-id"),
            (
                json!({"client_id": "mount-id"}),
                &ConnectorContext::default(),
                "mount-id",
            ),
        ] {
            let config: OneDriveConfig =
                serde_json::from_value(settings).expect("settings");
            let connector = config
                .create_connector("drive".into(), context)
                .expect("connector");
            let flow = connector
                .authorization()
                .and_then(|auth| auth.redirect())
                .expect("redirect");
            let start = flow
                .begin_redirect("https://app.example/callback")
                .await
                .expect("begin");
            let url = url::Url::parse(&start.authorization_url).expect("URL");
            assert!(
                url.query_pairs()
                    .any(|(key, value)| key == "client_id" && value == expected)
            );
            if expected == "app-id" {
                assert!(
                    serde_json::to_value(config)
                        .expect("serialize config")
                        .get("client_id")
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn onedrive_client_id_rejects_missing_and_blank_settings() {
        let default =
            ConnectorContext::new(Some("app-id".into())).expect("app default");
        for (settings, context, guidance) in [
            (
                json!({}),
                &ConnectorContext::default(),
                "set storage.client_id or provide an application OneDrive client ID",
            ),
            (
                json!({"client_id": ""}),
                &default,
                "storage.client_id must not be blank",
            ),
            (
                json!({"client_id": " \t"}),
                &default,
                "storage.client_id must not be blank",
            ),
        ] {
            let config: OneDriveConfig =
                serde_json::from_value(settings).expect("settings");
            assert!(matches!(
                config.create_connector("drive".into(), context),
                Err(ConnectStorageError::Failed { kind: "onedrive", message }) if message == guidance
            ));
        }
        assert!(matches!(
            ConnectorContext::new(Some(" \t".into())),
            Err(ConnectStorageError::Failed { kind: "onedrive", message }) if message == "application OneDrive client ID must not be blank"
        ));
    }

    #[tokio::test]
    async fn onedrive_client_id_requires_sign_in_for_changed_or_unbound_grants()
    {
        let original = ConnectorContext::new(Some("original-app".into()))
            .expect("original default");
        let replacement = ConnectorContext::new(Some("replacement-app".into()))
            .expect("replacement default");
        let mut config = config();
        config.client_id = None;
        config.binding =
            Some(config.resolve_binding(&original).expect("grant binding"));
        let bound = serde_json::to_value(&config).expect("saved config");
        let mut unbound = bound.clone();
        unbound["binding"] = Value::Null;
        let mut pinned = bound.clone();
        pinned["client_id"] = json!("original-app");
        for (saved, context, authenticated) in [
            (bound.clone(), &original, true),
            (bound, &replacement, false),
            (pinned, &replacement, true),
            (unbound, &original, false),
        ] {
            let config: OneDriveConfig =
                serde_json::from_value(saved).expect("saved settings");
            let connector = config
                .create_connector("drive".into(), context)
                .expect("connector");
            let result = connector.connect().await;
            if authenticated {
                assert!(result.is_ok());
            } else {
                assert!(matches!(
                    result,
                    Err(ConnectStorageError::NotAuthenticated {
                        kind: "onedrive"
                    })
                ));
                let auth =
                    connector.authorization().expect("can sign in again");
                assert!(auth.credential_snapshot(0).is_none());
            }
        }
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
            Err(ConnectStorageError::Failed {
                kind: "onedrive",
                ..
            })
        ));
    }
}
