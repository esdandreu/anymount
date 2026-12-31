//! Implements OneDrive storage and authorization.

mod grant_binding;
mod oauth_runtime;
mod one_drive_connector;
mod one_drive_storage;
mod one_drive_write_session;

pub use one_drive_storage::OneDriveStorage;

use crate::domain::{
    AuthorizationError, ConnectStorageError, DefaultOneDriveClientId,
    StorageConfig, StorageConnector, StorageField, StorageKind,
};
use grant_binding::GrantBinding;
use oauth_runtime::OAuthRuntime;
use one_drive_connector::{OneDriveConnector, RequestCredential};
use serde::{Deserialize, Serialize};
use std::{any::Any, fmt, path::PathBuf};

const DEFAULT_TOKEN_EXPIRY_BUFFER_SECS: u64 = 60;
const COMPILED_CLIENT_ID: Option<&str> =
    option_env!("ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID");

/// Encodes OneDrive credentials directly in the host's local configuration.
///
/// An explicit `client_id` overrides any application or build-time default.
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
        deployment_default: Option<&str>,
    ) -> Result<GrantBinding, ConnectStorageError> {
        let endpoint = self.endpoint.trim_end_matches('/');
        if !matches!(
            endpoint,
            "https://graph.microsoft.com/v1.0"
                | "https://graph.microsoft.com/beta"
        ) {
            return Err(connect_error(AuthorizationError::Setup));
        }
        let client_id = resolve_client_id(
            self.client_id.as_deref(),
            deployment_default,
            inventory::iter::<DefaultOneDriveClientId>,
            COMPILED_CLIENT_ID,
        )
        .map_err(|message| ConnectStorageError::Failed {
            kind: Self::KIND.kind(),
            message: message.into(),
        })?;
        Ok(GrantBinding {
            provider: Self::KIND.kind().into(),
            client_id: client_id.into(),
            authority: "https://login.microsoftonline.com/common/oauth2/v2.0"
                .into(),
            resource: endpoint.into(),
        })
    }

    fn create_connector_with_default(
        &self,
        identity: String,
        deployment_default: Option<&str>,
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError> {
        let binding = self.resolve_binding(deployment_default)?;
        let runtime = OAuthRuntime::new().map_err(connect_error)?;
        Ok(Box::new(OneDriveConnector::new(
            self.clone(),
            identity,
            binding,
            runtime,
        )))
    }
}

fn resolve_client_id<'a>(
    explicit: Option<&'a str>,
    deployment_default: Option<&'a str>,
    registrations: impl IntoIterator<Item = &'static DefaultOneDriveClientId>,
    compiled: Option<&'static str>,
) -> Result<&'a str, &'static str> {
    let (client_id, blank_error) = match (explicit, deployment_default) {
        (Some(id), _) => (id, "storage.client_id must not be blank"),
        (None, Some(id)) => {
            (id, "application OneDrive client ID must not be blank")
        }
        (None, None) => {
            let mut registrations = registrations.into_iter();
            if let Some(default) = registrations.next() {
                if registrations.next().is_some() {
                    return Err(
                        "multiple OneDrive client IDs are registered; register only one or set storage.client_id",
                    );
                }
                (default.0, "registered OneDrive client ID must not be blank")
            } else if let Some(id) = compiled {
                (id, "ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID must not be blank")
            } else {
                return Err(
                    "set storage.client_id, provide an application OneDrive client ID, or set ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID at build time",
                );
            }
        }
    };
    if client_id.trim().is_empty() {
        return Err(blank_error);
    }
    Ok(client_id)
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
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError> {
        self.create_connector_with_default(identity, None)
    }
}

impl OneDriveStorage {
    /// Returns whether OneDrive has a usable linked or build-time default ID.
    pub fn has_default_client_id() -> bool {
        resolve_client_id(
            None,
            None,
            inventory::iter::<DefaultOneDriveClientId>,
            COMPILED_CLIENT_ID,
        )
        .is_ok()
    }

    /// Creates a storage connector with a deployment default for OneDrive.
    ///
    /// An explicit OneDrive `client_id` takes precedence. Other storage
    /// providers create their connectors normally.
    ///
    /// # Errors
    ///
    /// Returns the provider's setup error if connector creation fails.
    pub fn create_connector_with_default(
        config: &dyn StorageConfig,
        identity: String,
        client_id: &str,
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError> {
        if let Some(config) =
            (config as &dyn Any).downcast_ref::<OneDriveConfig>()
        {
            config.create_connector_with_default(identity, Some(client_id))
        } else {
            config.create_connector(identity)
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod test_utils;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{
        OneDriveConfig, OneDriveStorage, resolve_client_id,
        test_utils::{FakeOAuthRuntime, config, connector, with_runtime},
    };
    use crate::domain::{
        ConnectStorageError, DefaultOneDriveClientId, StorageConfig,
        StorageConnector, StorageField, StorageKind,
    };
    use serde_json::{Value, json};

    #[test]
    fn onedrive_client_id_prefers_explicit_then_deployment_then_linked() {
        const DUPLICATE: &[DefaultOneDriveClientId] = &[
            DefaultOneDriveClientId("first"),
            DefaultOneDriveClientId("second"),
        ];
        for (explicit, deployment, registrations, expected) in [
            (Some("mount-id"), Some("host-id"), DUPLICATE, "mount-id"),
            (None, Some("host-id"), DUPLICATE, "host-id"),
            (
                None,
                None,
                &[DefaultOneDriveClientId("linked-id")],
                "linked-id",
            ),
            (None, None, &[], "compiled-id"),
        ] {
            assert_eq!(
                resolve_client_id(
                    explicit,
                    deployment,
                    registrations,
                    Some("compiled-id"),
                )
                .expect("client ID"),
                expected,
            );
        }
    }

    #[test]
    fn onedrive_client_id_rejects_missing_blank_and_duplicate_defaults() {
        const UNREGISTERED: &[DefaultOneDriveClientId] = &[];
        for (explicit, deployment, registrations, compiled, guidance) in [
            (
                None,
                None,
                UNREGISTERED,
                None,
                "set storage.client_id, provide an application OneDrive client ID, or set ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID at build time",
            ),
            (
                Some(" \t"),
                Some("host-id"),
                &[],
                Some("compiled-id"),
                "storage.client_id must not be blank",
            ),
            (
                None,
                Some(" \t"),
                &[DefaultOneDriveClientId("linked-id")],
                Some("compiled-id"),
                "application OneDrive client ID must not be blank",
            ),
            (
                None,
                None,
                &[DefaultOneDriveClientId(" \t")],
                Some("compiled-id"),
                "registered OneDrive client ID must not be blank",
            ),
            (
                None,
                None,
                &[],
                Some(" \t"),
                "ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID must not be blank",
            ),
            (
                None,
                None,
                &[
                    DefaultOneDriveClientId("same"),
                    DefaultOneDriveClientId("same"),
                ],
                Some("compiled-id"),
                "multiple OneDrive client IDs are registered; register only one or set storage.client_id",
            ),
        ] {
            assert_eq!(
                resolve_client_id(
                    explicit,
                    deployment,
                    registrations,
                    compiled
                ),
                Err(guidance),
            );
        }
    }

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

    async fn assert_redirect_client_id(
        connector: &dyn StorageConnector,
        expected: &str,
    ) {
        let flow = connector
            .authorization()
            .and_then(|auth| auth.redirect())
            .expect("redirect");
        let start = flow
            .begin_redirect("https://app.example/callback")
            .await
            .expect("begin");
        let url = url::Url::parse(&start.authorization_url).expect("URL");
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("login.microsoftonline.com"));
        assert_eq!(url.path(), "/common/oauth2/v2.0/authorize");
        let (_, client_id) = url
            .query_pairs()
            .find(|(key, _)| key == "client_id")
            .expect("client ID");
        assert_eq!(client_id, expected);
    }

    #[tokio::test]
    async fn onedrive_client_id_uses_explicit_override_or_deployment_default() {
        for (settings, expected) in [
            (json!({"type": "onedrive"}), "app-id"),
            (json!({"type": "onedrive", "client_id": null}), "app-id"),
            (
                json!({"type": "onedrive", "client_id": "mount-id"}),
                "mount-id",
            ),
        ] {
            let config: Box<dyn StorageConfig> =
                serde_json::from_value(settings).expect("settings");
            let connector = OneDriveStorage::create_connector_with_default(
                config.as_ref(),
                "drive".into(),
                "app-id",
            )
            .expect("connector");
            assert_redirect_client_id(connector.as_ref(), expected).await;
        }
    }

    #[tokio::test]
    async fn onedrive_client_id_uses_compiled_default_for_oauth() {
        let config: Box<dyn StorageConfig> =
            serde_json::from_value(json!({"type": "onedrive"}))
                .expect("settings");
        let result = config.create_connector("drive".into());
        let guidance = match option_env!("ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID")
        {
            Some(expected) if !expected.trim().is_empty() => {
                let connector =
                    result.expect("connector with compiled default");
                assert_redirect_client_id(connector.as_ref(), expected).await;
                return;
            }
            Some(_) => "ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID must not be blank",
            None => {
                "set storage.client_id, provide an application OneDrive client ID, or set ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID at build time"
            }
        };
        assert!(matches!(
            result,
            Err(ConnectStorageError::Failed { kind: "onedrive", message }) if message == guidance
        ));
    }

    #[tokio::test]
    async fn onedrive_client_id_requires_sign_in_for_changed_or_unbound_grants()
    {
        let original = "original-app";
        let replacement = "replacement-app";
        let mut config = config();
        config.client_id = None;
        config.binding = Some(
            config
                .resolve_binding(Some(original))
                .expect("grant binding"),
        );
        let bound = serde_json::to_value(&config).expect("saved config");
        let mut unbound = bound.clone();
        unbound["binding"] = Value::Null;
        let mut pinned = bound.clone();
        pinned["client_id"] = json!("original-app");
        for (saved, deployment_default, authenticated) in [
            (bound.clone(), original, true),
            (bound, replacement, false),
            (pinned, replacement, true),
            (unbound, original, false),
        ] {
            let config: OneDriveConfig =
                serde_json::from_value(saved).expect("saved settings");
            let connector = OneDriveStorage::create_connector_with_default(
                &config,
                "drive".into(),
                deployment_default,
            )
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
